//! One engine per project, started when needed and stopped when idle.

use std::{
    collections::HashMap,
    ops::Deref,
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};

use copilot_sdk::Model;
use parking_lot::Mutex;
use serde::Serialize;
use tokio::{
    runtime::Handle,
    sync::{OnceCell, OwnedSemaphorePermit, Semaphore},
    time::{Duration, Instant, timeout},
};
use tokio_util::task::TaskTracker;

use crate::{
    engine::{Engine, EngineConfig, Error},
    limits::{ENGINE_IDLE, ENGINE_MAX_AGE, MAX_ENGINES, STOP_TIMEOUT, SWEEP_INTERVAL},
};

/// One project's engine. It stops when the last lease and the map let go of it.
struct Slot {
    engine: OnceCell<(Engine, OwnedSemaphorePermit)>,
    token: Option<String>,
    created: Instant,
    last_used: Mutex<Instant>,
    leases: AtomicUsize,
    stopping: TaskTracker,
}

impl Slot {
    fn is_leased(&self) -> bool {
        self.leases.load(Ordering::Acquire) > 0
    }

    fn is_dead(&self) -> bool {
        self.engine.get().is_some_and(|(engine, _)| !engine.is_alive())
    }

    fn is_old(&self) -> bool {
        self.created.elapsed() > ENGINE_MAX_AGE
    }

    fn is_unused(&self) -> bool {
        !self.is_leased() && self.last_used.lock().elapsed() > ENGINE_IDLE
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // The permit goes last: a new engine starts only once this process is
        // gone. Without a tokio runtime, dropping the engine kills it.
        if let (Some((engine, permit)), Ok(runtime)) = (self.engine.take(), Handle::try_current()) {
            self.stopping.spawn_on(
                async move {
                    engine.stop().await;
                    drop(engine);
                    drop(permit);
                },
                &runtime,
            );
        }
    }
}

/// Keeps an engine from being stopped while it is in use.
pub struct Lease(Arc<Slot>);

impl Lease {
    fn new(slot: Arc<Slot>) -> Self {
        slot.leases.fetch_add(1, Ordering::AcqRel);
        *slot.last_used.lock() = Instant::now();
        Self(slot)
    }
}

impl Clone for Lease {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl Deref for Lease {
    type Target = Engine;

    fn deref(&self) -> &Engine {
        &self.0.engine.get().expect("leased once started").0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        *self.0.last_used.lock() = Instant::now();
        self.0.leases.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineStatus {
    pub project_id: String,
    pub session_count: usize,
    pub active_requests: usize,
    pub idle_ms: u64,
    pub age_ms: u64,
}

pub struct Engines {
    config: EngineConfig,
    slots: Arc<Mutex<HashMap<String, Arc<Slot>>>>,
    limit: usize,
    /// Counts processes, including those still stopping.
    room: Arc<Semaphore>,
    stopping: TaskTracker,
}

impl Engines {
    /// Must be called within a tokio runtime.
    pub fn new(config: EngineConfig) -> Self {
        Self::with_limit(config, MAX_ENGINES)
    }

    /// For machines without room for [`MAX_ENGINES`] processes.
    pub fn with_limit(config: EngineConfig, limit: usize) -> Self {
        let slots = Arc::new(Mutex::new(HashMap::new()));
        tokio::spawn(sweep(Arc::downgrade(&slots)));
        Self {
            config,
            slots,
            limit,
            room: Arc::new(Semaphore::new(limit)),
            stopping: TaskTracker::new(),
        }
    }

    /// The project's engine, started if needed. Requests that come at the same
    /// time share one start.
    pub async fn get(&self, project: &str, token: Option<&str>) -> Result<Lease, Error> {
        let (lease, retired) = self.lease(project, token)?;
        drop(retired);
        let token = lease.0.token.as_deref();
        let started = lease.0.engine.get_or_try_init(|| self.start(token)).await;
        if let Err(error) = started {
            self.remove(project, &lease.0);
            return Err(error);
        }
        Ok(lease)
    }

    async fn start(&self, token: Option<&str>) -> Result<(Engine, OwnedSemaphorePermit), Error> {
        let permit = match timeout(STOP_TIMEOUT, self.room.clone().acquire_owned()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => return Err(Error::Stopped),
            Err(_) => return Err(Error::Busy),
        };
        let config = EngineConfig {
            github_token: token.map(Into::into),
            ..self.config.clone()
        };
        let engine = Engine::start(config).await?;
        if self.room.is_closed() {
            return Err(Error::Stopped);
        }
        Ok((engine, permit))
    }

    /// The models a GitHub token gives access to, or why it does not.
    pub async fn check_token(&self, token: &str) -> Result<Vec<Model>, Error> {
        let (engine, _permit) = self.start(Some(token)).await?;
        let models = engine.models().await;
        engine.stop().await;
        models
    }

    /// Finds or adds the project's slot. Returns the slot it replaces too, to be
    /// dropped outside the lock.
    fn lease(
        &self,
        project: &str,
        token: Option<&str>,
    ) -> Result<(Lease, Option<Arc<Slot>>), Error> {
        let mut slots = self.slots.lock();
        if self.room.is_closed() {
            return Err(Error::Stopped);
        }
        let mut retired = None;
        if let Some(slot) = slots.get(project) {
            let same_user = slot.token.as_deref() == token;
            if !slot.is_dead() {
                if same_user && (slot.is_leased() || !slot.is_old()) {
                    return Ok((Lease::new(slot.clone()), None));
                }
                if slot.is_leased() {
                    // Work already running is paid for by someone else's account.
                    return Err(Error::Busy);
                }
            }
            retired = slots.remove(project);
        }
        if slots.len() >= self.limit {
            let unused = slots
                .iter()
                .filter(|(_, slot)| !slot.is_leased())
                .min_by_key(|(_, slot)| *slot.last_used.lock())
                .map(|(project, _)| project.clone())
                .ok_or(Error::Busy)?;
            retired = slots.remove(&unused);
        }
        let now = Instant::now();
        let slot = Arc::new(Slot {
            engine: OnceCell::new(),
            token: token.map(Into::into),
            created: now,
            last_used: Mutex::new(now),
            leases: AtomicUsize::new(0),
            stopping: self.stopping.clone(),
        });
        slots.insert(project.into(), slot.clone());
        Ok((Lease::new(slot), retired))
    }

    fn remove(&self, project: &str, slot: &Arc<Slot>) {
        let mut slots = self.slots.lock();
        if slots.get(project).is_some_and(|current| Arc::ptr_eq(current, slot)) {
            let removed = slots.remove(project);
            drop(slots);
            drop(removed);
        }
    }

    /// The project's engine if it is running, to stop work in it.
    pub fn running(&self, project: &str) -> Option<Lease> {
        let slot = self.slots.lock().get(project).cloned()?;
        slot.engine.initialized().then(|| Lease::new(slot))
    }

    /// Runs `work`, and once more on a fresh engine if the first was not
    /// allowed in. Others still using the old engine are not disturbed.
    pub async fn with_retry<T, F: Future<Output = Result<T, Error>>>(
        &self,
        project: &str,
        token: Option<&str>,
        work: impl Fn(Lease) -> F,
    ) -> Result<(T, Lease), Error> {
        let lease = self.get(project, token).await?;
        match work(lease.clone()).await {
            Ok(value) => Ok((value, lease)),
            Err(error) if error.is_auth() => {
                tracing::info!(%error, "retrying with a fresh AI engine");
                self.remove(project, &lease.0);
                drop(lease);
                let lease = self.get(project, token).await?;
                Ok((work(lease.clone()).await?, lease))
            }
            Err(error) => Err(error),
        }
    }

    /// Stops the project's engine at once, along with work running in it.
    pub async fn evict(&self, project: &str) {
        let slot = self.slots.lock().remove(project);
        if let Some((engine, _)) = slot.as_ref().and_then(|slot| slot.engine.get()) {
            engine.stop().await;
        }
    }

    pub fn status(&self) -> Vec<EngineStatus> {
        let slots = self.slots.lock();
        slots
            .iter()
            .map(|(project, slot)| EngineStatus {
                project_id: project.clone(),
                session_count: slot.engine.get().map_or(0, |(engine, _)| engine.session_count()),
                active_requests: slot.leases.load(Ordering::Acquire),
                idle_ms: millis(slot.last_used.lock().elapsed()),
                age_ms: millis(slot.created.elapsed()),
            })
            .collect()
    }

    /// Stops every engine and waits until their processes are gone.
    pub async fn stop_all(&self) {
        let slots = std::mem::take(&mut *self.slots.lock());
        for slot in slots.into_values() {
            self.stopping.spawn(async move {
                if let Some((engine, _)) = slot.engine.get() {
                    engine.stop().await;
                }
            });
        }
        self.stopping.close();
        self.stopping.wait().await;
        self.stopping.reopen();
    }

    /// Like [`stop_all`](Self::stop_all), and starts no more after it.
    pub async fn shut_down(&self) {
        self.room.close();
        self.stop_all().await;
    }
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

/// Lets go of engines that are idle, old or dead, until the pool is gone.
async fn sweep(slots: Weak<Mutex<HashMap<String, Arc<Slot>>>>) {
    loop {
        tokio::time::sleep(SWEEP_INTERVAL).await;
        let Some(slots) = slots.upgrade() else {
            return;
        };
        let unused: Vec<_> = slots
            .lock()
            .extract_if(|_, slot| {
                slot.is_dead() || slot.is_unused() || !slot.is_leased() && slot.is_old()
            })
            .collect();
        drop(unused);
    }
}
