use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
    thread,
};

use crate::{CancelToken, DirectoryReader, EntryKind, FileId, RawEntry, ReadFailure};

type Listing = Result<Vec<RawEntry>, ReadFailure>;
type Job = (PathBuf, FileId, mpsc::Sender<Listing>);

pub(crate) struct Prefetch {
    jobs: mpsc::Sender<Job>,
    outstanding: HashMap<PathBuf, mpsc::Receiver<Listing>>,
    limit: usize,
    per_folder: usize,
}

impl Prefetch {
    pub(crate) fn run<T>(
        reader: &(dyn DirectoryReader + Sync),
        cancel: &CancelToken,
        workers: usize,
        scan: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let (jobs, incoming) = mpsc::channel::<Job>();
        let incoming = Mutex::new(incoming);
        thread::scope(|scope| {
            // Keep both queued jobs and completed listings within one budget.
            let mut prefetch = Self {
                jobs,
                outstanding: HashMap::new(),
                limit: workers * 4,
                per_folder: workers,
            };
            for _ in 0..workers {
                let incoming = &incoming;
                scope.spawn(move || {
                    loop {
                        let next = incoming.lock().unwrap().recv();
                        let Ok((path, id, reply)) = next else { break };
                        let result = if cancel.is_cancelled() {
                            Err(ReadFailure::cancelled())
                        } else {
                            reader.entries(&path, Some(id), cancel)
                        };
                        // Even queued jobs must answer while the traversal is waiting.
                        let _ = reply.send(result);
                    }
                });
            }
            scan(&mut prefetch)
        })
    }

    pub(crate) fn next_listing<'a>(
        &mut self,
        path: &Path,
        parent: &Path,
        siblings: impl Iterator<Item = &'a RawEntry>,
        device: u64,
    ) -> Option<Listing> {
        let current = self.outstanding.remove(path);
        // Only queue siblings from the current listing. In particular, no
        // worker can recursively discover more work or cross a mount point.
        // Leave room for descendants rather than filling the queue at the root.
        let mut slots = self.per_folder.saturating_sub(
            self.outstanding
                .keys()
                .filter(|path| path.parent() == Some(parent))
                .count(),
        );
        for entry in siblings {
            let reserved = usize::from(current.is_some());
            if slots == 0 || self.outstanding.len() + reserved >= self.limit {
                break;
            }
            if entry.kind != EntryKind::Directory || entry.id.device != device {
                continue;
            }
            let path = parent.join(&entry.name);
            if self.outstanding.contains_key(&path) {
                continue;
            }
            let (reply, result) = mpsc::channel();
            if self.jobs.send((path.clone(), entry.id, reply)).is_err() {
                break;
            }
            self.outstanding.insert(path, result);
            slots -= 1;
        }
        current?.recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FailureKind, FileSystemReader};

    #[test]
    fn root_siblings_leave_queue_slots_for_nested_directories() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let id = FileId {
            device: 1,
            inode: 2,
        };
        let root = Path::new("/never-opened");
        let child = root.join("child");
        let entries: Vec<_> = (0..12)
            .map(|i| RawEntry::new(i.to_string(), EntryKind::Directory, 0, id))
            .collect();
        Prefetch::run(&FileSystemReader::new(), &cancel, 3, |queue| {
            queue.next_listing(&child, root, entries.iter(), id.device);
            assert_eq!(queue.outstanding.len(), 3);
            queue.next_listing(&child.join("current"), &child, entries.iter(), id.device);
            assert_eq!(queue.outstanding.len(), 6);
            assert!(queue.outstanding.contains_key(&child.join("0")));
        });
    }

    #[test]
    fn cancelled_queue_answers_waiters_without_listing() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let id = FileId {
            device: 1,
            inode: 2,
        };
        let parent = Path::new("/never-opened");
        let entries = [RawEntry::new("child", EntryKind::Directory, 0, id)];
        Prefetch::run(&FileSystemReader::new(), &cancel, 1, |queue| {
            assert!(
                queue
                    .next_listing(parent, parent, entries.iter(), id.device)
                    .is_none()
            );
            let error = queue
                .next_listing(&parent.join("child"), parent, [].iter(), id.device)
                .unwrap()
                .unwrap_err();
            assert_eq!(error.kind, FailureKind::Cancelled);
        });
    }
}
