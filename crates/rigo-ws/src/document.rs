//! One Yjs document per project, with a `Y.Text` per file under `files`.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use yrs::updates::decoder::Decode;
use yrs::{
    Doc, GetString, Map, MapRef, OffsetKind, Options, Out, ReadTxn, StateVector, Text, TextPrelim,
    TextRef, Transact, TransactionMut, Update, WriteTxn,
};

use crate::limits::{MAX_DOC_BYTES, MAX_FILE_BYTES, MAX_FILES_PER_ROOM, MAX_PENDING_BYTES};
use crate::storage::Storage;

#[derive(Debug)]
pub enum DocError {
    Malformed,
    /// The document hit its size limit; it frees up once the room empties.
    Full,
    TooManyFiles,
    Io(io::Error),
}

impl std::fmt::Display for DocError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed => f.write_str("malformed update"),
            Self::Full => f.write_str("document is too large"),
            Self::TooManyFiles => f.write_str("too many files open in this project"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for DocError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct EditResult {
    pub success: bool,
    pub occurrences: usize,
}

pub struct Document {
    storage: Storage,
    state: Mutex<State>,
    dirty: AtomicBool,
    /// Serialises disk access, so a file is loaded once and writes stay ordered.
    disk: tokio::sync::Mutex<()>,
}

struct State {
    doc: Doc,
    files: MapRef,
    /// Files loaded from disk, with a hash of what disk last held.
    loaded: HashMap<String, Option<u64>>,
    /// Upper estimate of the encoded size, corrected when it nears the limit.
    size: usize,
    pending: usize,
    full: bool,
}

fn hash(content: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    hasher.finish()
}

fn text<T: ReadTxn>(files: &MapRef, txn: &T, path: &str) -> Option<TextRef> {
    match files.get(txn, path) {
        Some(Out::YText(text)) => Some(text),
        _ => None,
    }
}

/// Replace only what changed. Rewriting the whole text on every AI write would
/// leave a tombstone run per write and send every client the whole file.
fn replace(txn: &mut TransactionMut, text: &TextRef, old: &str, new: &str) {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let units = |s: &str| s.encode_utf16().count() as u32;
    let at = units(&old[..prefix]);
    let removed = units(&old[prefix..old.len() - suffix]);
    if removed > 0 {
        text.remove_range(txn, at, removed);
    }
    text.insert(txn, at, &new[prefix..new.len() - suffix]);
}

impl State {
    fn grew(&mut self, by: usize) {
        self.size += by;
        if self.size > MAX_DOC_BYTES {
            self.size = self.encode().len();
            self.full = self.size > MAX_DOC_BYTES;
        }
    }

    fn encode(&self) -> Vec<u8> {
        self.doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    /// Runs one change and returns the update that carries it to clients.
    fn change(&mut self, f: impl FnOnce(&mut TransactionMut, &MapRef)) -> Vec<u8> {
        let update = {
            let mut txn = self.doc.transact_mut();
            f(&mut txn, &self.files);
            txn.encode_update_v1()
        };
        self.grew(update.len());
        update
    }
}

impl Document {
    pub fn new(storage: Storage) -> Self {
        let doc = Doc::with_options(Options {
            // JavaScript clients count UTF-16 units.
            offset_kind: OffsetKind::Utf16,
            // Deleted text is collected, not kept.
            skip_gc: false,
            ..Options::default()
        });
        let files = doc.get_or_insert_map("files");
        Self {
            storage,
            state: Mutex::new(State {
                doc,
                files,
                loaded: HashMap::new(),
                size: 0,
                pending: 0,
                full: false,
            }),
            dirty: AtomicBool::new(false),
            disk: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn encode(&self) -> Vec<u8> {
        self.lock().encode()
    }

    pub fn loaded_files(&self) -> usize {
        self.lock().loaded.len()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Applies an update from a client.
    pub fn apply(&self, bytes: &[u8]) -> Result<(), DocError> {
        // Bytes come from the network; a decoder bug must not take the room down.
        let update = catch_unwind(|| Update::decode_v1(bytes))
            .map_err(|_| DocError::Malformed)?
            .map_err(|_| DocError::Malformed)?;
        let mut state = self.lock();
        if state.full {
            return Err(DocError::Full);
        }
        let applied = catch_unwind(AssertUnwindSafe(|| {
            let mut txn = state.doc.transact_mut();
            txn.apply_update(update).map(|()| txn.has_missing_updates())
        }));
        let missing = match applied {
            Ok(Ok(missing)) => missing,
            Ok(Err(_)) => return Err(DocError::Malformed),
            Err(_) => {
                // The document may be half-changed. Refuse further edits and
                // never write it to disk; it is rebuilt when the room empties.
                state.full = true;
                state.loaded.clear();
                return Err(DocError::Malformed);
            }
        };
        state.pending = if missing {
            state.pending + bytes.len()
        } else {
            0
        };
        if state.pending > MAX_PENDING_BYTES {
            state.doc.transact_mut().prune_pending();
            state.pending = 0;
        }
        state.grew(bytes.len());
        self.dirty.store(true, Ordering::Release);
        Ok(())
    }

    /// Loads a file into the document on first use. Returns the update other
    /// clients need, or `None` if it was already loaded.
    pub async fn load(&self, path: &str) -> Result<Option<Vec<u8>>, DocError> {
        let is_loaded = || {
            let state = self.lock();
            if state.loaded.contains_key(path) {
                Ok(true)
            } else if state.full {
                Err(DocError::Full)
            } else if state.loaded.len() >= MAX_FILES_PER_ROOM {
                Err(DocError::TooManyFiles)
            } else {
                Ok(false)
            }
        };
        if is_loaded()? {
            return Ok(None);
        }
        let _disk = self.disk.lock().await;
        if is_loaded()? {
            return Ok(None);
        }
        let content = self.storage.read(path).await?.unwrap_or_default();

        let mut state = self.lock();
        let mut on_disk = Some(hash(&content));
        let update = state.change(|txn, files| {
            let text = text(files, txn, path)
                .unwrap_or_else(|| files.insert(txn, path, TextPrelim::new("")));
            if text.len(txn) == 0 {
                text.insert(txn, 0, &content);
            } else {
                // A client got here first; its text wins and is saved.
                on_disk = None;
            }
        });
        state.loaded.insert(path.to_owned(), on_disk);
        Ok(Some(update))
    }

    /// The file must be loaded. Returns the update to broadcast.
    pub fn write(&self, path: &str, content: &str) -> Result<Vec<u8>, DocError> {
        self.update_text(path, |_| Some(content.to_owned()))
            .map(Option::unwrap_or_default)
    }

    /// The file must be loaded.
    pub fn edit(
        &self,
        path: &str,
        old: &str,
        new: &str,
        all: bool,
    ) -> Result<(EditResult, Option<Vec<u8>>), DocError> {
        let mut result = EditResult {
            success: false,
            occurrences: 0,
        };
        let update = self.update_text(path, |content| {
            let found = content.matches(old).count();
            result.occurrences = found;
            if found == 0 || (found > 1 && !all) {
                return None;
            }
            result.success = true;
            Some(content.replace(old, new))
        })?;
        Ok((result, update))
    }

    fn update_text(
        &self,
        path: &str,
        f: impl FnOnce(&str) -> Option<String>,
    ) -> Result<Option<Vec<u8>>, DocError> {
        let mut state = self.lock();
        if state.full {
            return Err(DocError::Full);
        }
        let current = {
            let txn = state.doc.transact();
            text(&state.files, &txn, path)
                .map(|t| t.get_string(&txn))
                .unwrap_or_default()
        };
        let Some(next) = f(&current) else {
            return Ok(None);
        };
        if next.len() > MAX_FILE_BYTES {
            return Err(DocError::Full);
        }
        let update = state.change(|txn, files| {
            let text = text(files, txn, path)
                .unwrap_or_else(|| files.insert(txn, path, TextPrelim::new("")));
            replace(txn, &text, &current, &next);
        });
        self.dirty.store(true, Ordering::Release);
        Ok(Some(update))
    }

    /// Writes files whose text differs from what disk last held.
    pub async fn persist(&self) -> io::Result<()> {
        // Checked under the lock: while another call is still writing, the flag
        // is already clear but the files are not on disk yet.
        let _disk = self.disk.lock().await;
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return Ok(());
        }
        let changed: Vec<(String, String, u64)> = {
            let state = self.lock();
            let txn = state.doc.transact();
            state
                .loaded
                .iter()
                .filter_map(|(path, on_disk)| {
                    let content = text(&state.files, &txn, path)?.get_string(&txn);
                    let hash = hash(&content);
                    (*on_disk != Some(hash)).then(|| (path.clone(), content, hash))
                })
                .collect()
        };
        let mut failed = None;
        for (path, content, hash) in changed {
            match self.storage.write(&path, content).await {
                Ok(()) => {
                    if let Some(on_disk) = self.lock().loaded.get_mut(&path) {
                        *on_disk = Some(hash);
                    }
                }
                Err(e) => failed = Some(e),
            }
        }
        match failed {
            Some(e) => {
                self.dirty.store(true, Ordering::Release);
                Err(e)
            }
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp() -> (PathBuf, Document) {
        let dir = std::env::temp_dir().join(format!("rigo-doc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        (dir.clone(), Document::new(Storage::new(dir)))
    }

    fn content(doc: &Document, path: &str) -> String {
        let state = doc.lock();
        let txn = state.doc.transact();
        text(&state.files, &txn, path).unwrap().get_string(&txn)
    }

    #[tokio::test]
    async fn writes_keep_utf16_offsets_and_reach_disk() {
        let (dir, doc) = temp();
        std::fs::write(dir.join("a.txt"), "😀 satu 😀 dua").unwrap();
        std::fs::write(dir.join("untouched.txt"), "x").unwrap();
        doc.load("a.txt").await.unwrap();
        doc.load("untouched.txt").await.unwrap();
        for next in ["😀 satu 😃 dua", "", "é😀", "é😀é😀", "abc"] {
            doc.write("a.txt", next).unwrap();
            assert_eq!(content(&doc, "a.txt"), next);
        }
        // A file nobody edited must not be overwritten with a stale copy.
        std::fs::write(dir.join("untouched.txt"), "changed elsewhere").unwrap();
        doc.persist().await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "abc");
        assert_eq!(
            std::fs::read_to_string(dir.join("untouched.txt")).unwrap(),
            "changed elsewhere"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn edits_follow_the_replace_all_rules() {
        let (dir, doc) = temp();
        doc.load("a").await.unwrap();
        doc.write("a", "x y x").unwrap();
        let edit = |old, new, all| doc.edit("a", old, new, all).unwrap().0;
        assert_eq!(
            edit("z", "q", false),
            EditResult {
                success: false,
                occurrences: 0
            }
        );
        assert_eq!(
            edit("x", "q", false),
            EditResult {
                success: false,
                occurrences: 2
            }
        );
        // The replacement containing the search text must not be replaced again.
        assert_eq!(
            edit("x", "xx", true),
            EditResult {
                success: true,
                occurrences: 2
            }
        );
        assert_eq!(content(&doc, "a"), "xx y xx");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn rewriting_a_file_forever_does_not_grow_the_document() {
        let (dir, doc) = temp();
        doc.load("a").await.unwrap();
        let body = "line of code\n".repeat(200);
        let mut early = 0;
        for i in 0..20_000 {
            doc.write("a", &format!("{body}{i}\n{body}")).unwrap();
            if i == 1_000 {
                early = doc.encode().len();
            }
        }
        let late = doc.encode().len();
        assert!(
            late < early + 1024,
            "document grew from {early} to {late} bytes"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn malformed_and_dangling_updates_are_contained() {
        let (dir, doc) = temp();
        assert!(matches!(
            doc.apply(&[1, 2, 3, 255, 255]),
            Err(DocError::Malformed)
        ));

        // Updates whose predecessors never arrive must not pile up.
        let other = Doc::new();
        let t = other.get_or_insert_text("t");
        t.insert(&mut other.transact_mut(), 0, "missing");
        let chunk = "y".repeat(100_000);
        for _ in 0..30 {
            let mut txn = other.transact_mut();
            t.push(&mut txn, &chunk);
            let update = txn.encode_update_v1();
            drop(txn);
            doc.apply(&update).unwrap();
            assert!(doc.lock().pending <= MAX_PENDING_BYTES);
        }
        assert!(doc.encode().len() <= MAX_PENDING_BYTES + 200_000);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_document_stops_growing_at_its_limit() {
        let (dir, doc) = temp();
        let other = Doc::new();
        let t = other.get_or_insert_text("t");
        let chunk = "z".repeat(MAX_DOC_BYTES / 4);
        let mut results = Vec::new();
        for _ in 0..8 {
            let mut txn = other.transact_mut();
            t.push(&mut txn, &chunk);
            let update = txn.encode_update_v1();
            drop(txn);
            results.push(doc.apply(&update).is_ok());
        }
        assert!(results[0] && !results[7]);
        assert!(doc.encode().len() <= MAX_DOC_BYTES + chunk.len() + 1024);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
