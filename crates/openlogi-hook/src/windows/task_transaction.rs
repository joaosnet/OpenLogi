//! Replaces a set of scheduled tasks as one change: either every task is the new
//! one, or every task is what it was before. Without this, a refusal on the second
//! task of a camera would leave an off task and an on task that belong to different
//! requests, or delete a permission that worked.

/// A task definition and who may use it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TaskState {
    /// The task XML.
    pub(super) xml: String,
    /// The access list, as SDDL text.
    pub(super) dacl: String,
}

/// The tasks of one folder. Every error is a finished report line.
pub(super) trait TaskStore {
    /// The task `leaf`, or `None` when Windows says that it does not exist.
    fn read(&self, leaf: &str) -> Result<Option<TaskState>, String>;
    /// Creates or replaces the task `leaf`.
    fn write(&self, leaf: &str, task: &TaskState) -> Result<(), String>;
    /// Deletes the task `leaf`.
    fn delete(&self, leaf: &str) -> Result<(), String>;
}

/// Writes every `(leaf, task)` pair, and checks with `accepts` the access list
/// Windows kept for it.
///
/// Every earlier task is read first; nothing is changed when one cannot be read.
/// The first failure stops the run and puts the earlier tasks back. The error holds
/// that failure, then one line per task that could not be put back.
pub(super) fn replace_all(
    store: &impl TaskStore,
    tasks: &[(String, TaskState)],
    accepts: impl Fn(&str) -> bool,
) -> Result<(), Vec<String>> {
    let before = tasks
        .iter()
        .map(|(leaf, _)| store.read(leaf))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|failure| vec![failure])?;
    for (index, (leaf, task)) in tasks.iter().enumerate() {
        let Err(failure) = write_checked(store, leaf, task, &accepts) else {
            continue;
        };
        let mut failures = vec![failure];
        for ((leaf, _), earlier) in tasks.iter().zip(&before).take(index + 1).rev() {
            if let Err(failure) = put_back(store, leaf, earlier.as_ref()) {
                failures.push(failure);
            }
        }
        return Err(failures);
    }
    Ok(())
}

fn write_checked(
    store: &impl TaskStore,
    leaf: &str,
    task: &TaskState,
    accepts: impl Fn(&str) -> bool,
) -> Result<(), String> {
    store.write(leaf, task)?;
    match store.read(leaf)? {
        Some(kept) if accepts(&kept.dacl) => Ok(()),
        _ => Err(format!("{leaf}: Windows did not keep the task permissions")),
    }
}

/// Makes `leaf` what it was before. A task that is still unchanged is left alone.
/// One that was changed and cannot be restored is deleted, so no task stays with an
/// access list nobody checked; the app then asks for the permission again.
fn put_back(store: &impl TaskStore, leaf: &str, earlier: Option<&TaskState>) -> Result<(), String> {
    if let Ok(now) = store.read(leaf)
        && now.as_ref() == earlier
    {
        return Ok(());
    }
    let Some(earlier) = earlier else {
        return store
            .delete(leaf)
            .map_err(|failure| format!("not deleted: {failure}"));
    };
    let Err(failure) = store.write(leaf, earlier) else {
        return Ok(());
    };
    Err(match store.delete(leaf) {
        Ok(()) => format!("not restored, deleted instead: {failure}"),
        Err(error) => format!("not restored: {failure}; not deleted: {error}"),
    })
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    use super::*;

    const OFF: &str = "off-1";
    const ON: &str = "on-1";

    fn state(xml: &str, dacl: &str) -> TaskState {
        TaskState {
            xml: xml.to_owned(),
            dacl: dacl.to_owned(),
        }
    }

    fn wanted() -> Vec<(String, TaskState)> {
        vec![
            (OFF.to_owned(), state("new off", "mine")),
            (ON.to_owned(), state("new on", "mine")),
        ]
    }

    /// A folder in memory. Writes are counted from 1; `refused` lists the writes
    /// that change nothing and fail, `widened` the one that keeps another access list.
    #[derive(Default)]
    struct Folder {
        tasks: RefCell<BTreeMap<String, TaskState>>,
        writes: Cell<usize>,
        refused: Vec<usize>,
        widened: Option<usize>,
        unreadable: Option<&'static str>,
        delete_refused: bool,
    }

    impl Folder {
        fn with_earlier_pair() -> Self {
            let folder = Self::default();
            folder.tasks.borrow_mut().extend(earlier());
            folder
        }
    }

    fn earlier() -> BTreeMap<String, TaskState> {
        BTreeMap::from([
            (OFF.to_owned(), state("old off", "theirs")),
            (ON.to_owned(), state("old on", "theirs")),
        ])
    }

    impl TaskStore for Folder {
        fn read(&self, leaf: &str) -> Result<Option<TaskState>, String> {
            if self.unreadable == Some(leaf) {
                return Err(format!("{leaf}: unreadable"));
            }
            Ok(self.tasks.borrow().get(leaf).cloned())
        }

        fn write(&self, leaf: &str, task: &TaskState) -> Result<(), String> {
            self.writes.set(self.writes.get() + 1);
            if self.refused.contains(&self.writes.get()) {
                return Err(format!("{leaf}: refused"));
            }
            let mut kept = task.clone();
            if self.widened == Some(self.writes.get()) {
                "everyone".clone_into(&mut kept.dacl);
            }
            self.tasks.borrow_mut().insert(leaf.to_owned(), kept);
            Ok(())
        }

        fn delete(&self, leaf: &str) -> Result<(), String> {
            if self.delete_refused {
                return Err(format!("{leaf}: busy"));
            }
            self.tasks.borrow_mut().remove(leaf);
            Ok(())
        }
    }

    fn replace(folder: &Folder) -> Result<(), Vec<String>> {
        replace_all(folder, &wanted(), |dacl| dacl == "mine")
    }

    #[test]
    fn every_task_is_replaced() {
        let folder = Folder::with_earlier_pair();
        assert_eq!(replace(&folder), Ok(()));
        assert_eq!(*folder.tasks.borrow(), wanted().into_iter().collect());
    }

    #[test]
    fn a_refused_second_write_restores_the_earlier_pair() {
        let folder = Folder {
            refused: vec![2],
            ..Folder::with_earlier_pair()
        };
        assert_eq!(replace(&folder), Err(vec!["on-1: refused".to_owned()]));
        assert_eq!(*folder.tasks.borrow(), earlier());
    }

    #[test]
    fn a_refused_second_write_leaves_no_new_task_behind() {
        let folder = Folder {
            refused: vec![2],
            ..Folder::default()
        };
        assert_eq!(replace(&folder), Err(vec!["on-1: refused".to_owned()]));
        assert!(folder.tasks.borrow().is_empty());
    }

    #[test]
    fn a_half_pair_goes_back_to_the_half_it_was() {
        let folder = Folder {
            refused: vec![2],
            ..Folder::with_earlier_pair()
        };
        folder.tasks.borrow_mut().remove(ON);
        let before = folder.tasks.borrow().clone();
        assert!(replace(&folder).is_err());
        assert_eq!(*folder.tasks.borrow(), before);
    }

    #[test]
    fn an_access_list_windows_changed_restores_the_earlier_pair() {
        let folder = Folder {
            widened: Some(2),
            ..Folder::with_earlier_pair()
        };
        assert_eq!(
            replace(&folder),
            Err(vec![
                "on-1: Windows did not keep the task permissions".to_owned()
            ])
        );
        assert_eq!(*folder.tasks.borrow(), earlier());
    }

    /// Security software can refuse every write. The earlier tasks were never
    /// touched, so they are not deleted.
    #[test]
    fn untouched_tasks_survive_when_every_write_is_refused() {
        let folder = Folder {
            refused: vec![1, 2, 3, 4],
            ..Folder::with_earlier_pair()
        };
        assert_eq!(replace(&folder), Err(vec!["off-1: refused".to_owned()]));
        assert_eq!(*folder.tasks.borrow(), earlier());
    }

    #[test]
    fn a_changed_task_that_cannot_be_restored_is_deleted_and_reported() {
        let folder = Folder {
            refused: vec![2, 3],
            ..Folder::with_earlier_pair()
        };
        assert_eq!(
            replace(&folder),
            Err(vec![
                "on-1: refused".to_owned(),
                "not restored, deleted instead: off-1: refused".to_owned(),
            ])
        );
        assert_eq!(
            folder.tasks.borrow().keys().collect::<Vec<_>>(),
            vec![ON],
            "the untouched task stays"
        );
    }

    #[test]
    fn a_task_that_cannot_be_deleted_is_reported() {
        let folder = Folder {
            refused: vec![2],
            delete_refused: true,
            ..Folder::default()
        };
        assert_eq!(
            replace(&folder),
            Err(vec![
                "on-1: refused".to_owned(),
                "not deleted: off-1: busy".to_owned(),
            ])
        );
    }

    #[test]
    fn nothing_changes_when_an_earlier_task_cannot_be_read() {
        let folder = Folder {
            unreadable: Some(ON),
            ..Folder::with_earlier_pair()
        };
        assert_eq!(replace(&folder), Err(vec!["on-1: unreadable".to_owned()]));
        assert_eq!(folder.writes.get(), 0);
        assert_eq!(*folder.tasks.borrow(), earlier());
    }
}
