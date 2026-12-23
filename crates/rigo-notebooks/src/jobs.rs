//! Infographics that are being made, which takes minutes, and their pictures.

use std::{
    fs, io::Cursor, path::{Path, PathBuf}, sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use image::{ImageReader, Limits, codecs::jpeg::JpegEncoder, imageops::FilterType};
use parking_lot::Mutex;
use tokio::{sync::watch, time::timeout};

use crate::{
    limits::{
        JOB_AGE, MAX_JOBS, MAX_PICTURES, MAX_PIXELS_MEMORY, MAX_SIDE, MAX_WORKING, PICTURE_AGE, SIGN_IN_WAIT, WIDTH,
    },
    people::{Person, Place},
    words::Failure,
    work::Work,
};

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Working,
    /// After so long.
    Done(Duration),
    /// They did not sign in again in time.
    SignIn,
    Failed(String),
}

pub struct Job {
    pub id: String,
    person: String,
    url: String,
    pub since: Instant,
    /// When it was last asked about.
    pub asked: Mutex<Instant>,
    state: watch::Sender<State>,
    /// When it ended.
    ended: Mutex<Option<Instant>>,
}

impl Job {
    pub fn state(&self) -> State {
        self.state.borrow().clone()
    }

    /// Its state, after this time or when it ends.
    pub async fn wait(&self, limit: Duration) -> State {
        let mut state = self.state.subscribe();
        let _ = timeout(limit, state.wait_for(|state| *state != State::Working)).await;
        self.state()
    }

    fn end(&self, state: State) {
        *self.ended.lock() = Some(Instant::now());
        self.state.send_replace(state);
    }
}

pub struct Jobs {
    all: Mutex<Vec<Arc<Job>>>,
    folder: PathBuf,
    /// Large pictures are made smaller one after another.
    shrinking: Mutex<()>,
}

/// Makes a picture small enough for a chat.
fn shrink(bytes: &[u8]) -> Result<Vec<u8>, image::ImageError> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_PIXELS_MEMORY);
    reader.limits(limits);
    let mut picture = reader.decode()?;
    if picture.width() > WIDTH {
        let height = u64::from(picture.height()) * u64::from(WIDTH) / u64::from(picture.width());
        let height = u32::try_from(height).unwrap_or(MAX_SIDE).max(1);
        picture = picture.resize_exact(WIDTH, height, FilterType::Lanczos3);
    }
    let mut small = Vec::new();
    picture.to_rgb8().write_with_encoder(JpegEncoder::new_with_quality(&mut small, 85))?;
    Ok(small)
}

fn new_id() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis());
    Ok(format!("job_{time}_{}", hex::encode(bytes)))
}

impl Jobs {
    pub fn new(folder: PathBuf) -> Self {
        Self { all: Mutex::default(), folder, shrinking: Mutex::default() }
    }

    /// The one of this person.
    pub fn find(&self, id: &str, person: &str) -> Option<Arc<Job>> {
        self.all.lock().iter().find(|job| job.id == id && job.person == person).cloned()
    }

    /// One for the same source that is not done.
    pub fn working(&self, person: &str, url: &str) -> Option<Arc<Job>> {
        let all = self.all.lock();
        all.iter().find(|job| job.person == person && job.url == url && job.state() == State::Working).cloned()
    }

    pub fn start(self: &Arc<Self>, work: &Arc<Work>, person: &Arc<Person>, url: &str, place: Place, new: bool) -> Result<Arc<Job>, String> {
        let id = new_id()?;
        let mut all = self.all.lock();
        // Someone may have asked for the same at the same time.
        if let Some(job) = all.iter().find(|job| job.person == person.name && job.url == url && job.state() == State::Working) {
            return Ok(job.clone());
        }
        if all.iter().filter(|job| job.state() == State::Working).count() >= MAX_WORKING {
            return Err("Too many infographics are being made. Please try again in some minutes.".into());
        }
        while all.len() >= MAX_JOBS {
            let Some(at) = all.iter().position(|job| job.state() != State::Working) else { break };
            all.remove(at);
        }
        let now = Instant::now();
        let job = Arc::new(Job {
            id,
            person: person.name.clone(),
            url: url.to_owned(),
            since: now,
            asked: Mutex::new(now),
            state: watch::Sender::new(State::Working),
            ended: Mutex::default(),
        });
        all.push(job.clone());
        let (jobs, work, person, mine) = (self.clone(), work.clone(), person.clone(), job.clone());
        tokio::spawn(async move {
            // Also when it fails in a way that nobody thought of.
            let made = tokio::spawn({
                let (jobs, job) = (jobs.clone(), mine.clone());
                async move { jobs.make(&work, &person, &job, &place, new).await }
            });
            let state = match made.await {
                Ok(Ok(())) => State::Done(mine.since.elapsed()),
                Ok(Err(Failure::SignIn)) => State::SignIn,
                Ok(Err(Failure::Other(why))) => State::Failed(why),
                Ok(Err(Failure::Which(_))) | Err(_) => State::Failed("Something went wrong. Please try again.".into()),
            };
            tracing::info!("{}: {state:?}", mine.id);
            mine.end(state);
        });
        Ok(job)
    }

    async fn make(self: &Arc<Self>, work: &Work, person: &Person, job: &Job, place: &Place, new: bool) -> Result<(), Failure> {
        let draw = async || {
            let picture = work.draw(person, place, new).await?;
            work.picture(person, &picture).await
        };
        let start = Instant::now();
        let bytes = match draw().await {
            Err(Failure::SignIn) => {
                // Their browser may bring new cookies by itself.
                person.ask_to_sign_in();
                if !person.newer(start, SIGN_IN_WAIT).await {
                    return Err(Failure::SignIn);
                }
                draw().await?
            }
            drawn => drawn?,
        };
        let (jobs, file) = (self.clone(), self.file(&job.id).ok_or("not the name of a job")?);
        let kept = tokio::task::spawn_blocking(move || {
            let _one = jobs.shrinking.lock();
            let small = shrink(&bytes).map_err(|error| format!("The picture cannot be read: {error}"))?;
            let saved = fs::create_dir_all(&jobs.folder).and_then(|()| fs::write(file, small));
            saved.map_err(|error| format!("The picture cannot be saved: {error}"))
        });
        Ok(kept.await.map_err(|_| "The picture cannot be read")??)
    }

    fn file(&self, id: &str) -> Option<PathBuf> {
        let is_name = (1..=100).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
        is_name.then(|| self.folder.join(format!("{id}.jpg")))
    }

    pub async fn picture(&self, id: &str) -> Option<Vec<u8>> {
        tokio::fs::read(self.file(id)?).await.ok()
    }

    /// Forgets what ended some time ago, and removes old pictures.
    pub fn sweep(&self) {
        self.all.lock().retain(|job| job.ended.lock().is_none_or(|ended| ended.elapsed() < JOB_AGE));
        clean(&self.folder, PICTURE_AGE, MAX_PICTURES);
    }
}

fn clean(folder: &Path, age: Duration, most: usize) {
    let Ok(files) = fs::read_dir(folder) else { return };
    let pictures = files.flatten().filter(|file| file.path().extension().is_some_and(|kind| kind == "jpg"));
    let mut pictures: Vec<_> = pictures.filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file.path()))).collect();
    pictures.sort_by(|one, other| other.cmp(one));
    for (at, (made, file)) in pictures.iter().enumerate() {
        if at >= most || made.elapsed().is_ok_and(|since| since > age) {
            let _ = fs::remove_file(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, RgbaImage};

    #[test]
    fn pictures_become_small() {
        let mut large = Cursor::new(Vec::new());
        RgbaImage::from_pixel(2048, 1000, [200, 10, 10, 255].into()).write_to(&mut large, ImageFormat::Png).unwrap();
        let small = image::load_from_memory_with_format(&shrink(large.get_ref()).unwrap(), ImageFormat::Jpeg).unwrap();
        assert_eq!((small.width(), small.height()), (1024, 500));
        let pixel = small.to_rgb8().get_pixel(500, 200).0;
        assert!(pixel[0] > 190 && pixel[1] < 25, "{pixel:?}");
        let mut tiny = Cursor::new(Vec::new());
        RgbaImage::new(3, 2).write_to(&mut tiny, ImageFormat::WebP).unwrap();
        assert_eq!(image::load_from_memory(&shrink(tiny.get_ref()).unwrap()).unwrap().width(), 3);
        assert!(shrink(b"<html>Sign in</html>").is_err());
        let mut wide = Cursor::new(Vec::new());
        RgbaImage::new(MAX_SIDE + 1, 1).write_to(&mut wide, ImageFormat::Png).unwrap();
        assert!(shrink(wide.get_ref()).is_err());
    }

    #[tokio::test]
    async fn old_pictures_go() {
        let folder = tempfile::tempdir().unwrap();
        let jobs = Jobs::new(folder.path().to_owned());
        for name in ["a.jpg", "b.jpg", "c.jpg", "note.txt"] {
            fs::write(folder.path().join(name), "x").unwrap();
        }
        let old = fs::File::options().write(true).open(folder.path().join("b.jpg")).unwrap();
        old.set_modified(SystemTime::now() - PICTURE_AGE * 2).unwrap();
        jobs.sweep();
        assert!(jobs.picture("a").await.is_some() && jobs.picture("b").await.is_none());
        assert!(jobs.picture("../a").await.is_none());
        clean(folder.path(), PICTURE_AGE, 1);
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    }
}
