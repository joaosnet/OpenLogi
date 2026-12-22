//! Replaces a set of scheduled tasks as one change: either every task is the new
//! one, or every task is what it was before. Without this, a refusal on the second
//! task of a camera would leave an off task and an on task that belong to different
//! requests, or delete a permission that worked.
//!
//! Tasks that are not limited to one user, as an earlier version registered them, are no
//! permission: they are deleted, never put back.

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
    /// The name of every task.
    fn leaves(&self) -> Result<Vec<String>, String>;
    /// The task `leaf`, or `None` when Windows says that it does not exist.
    fn read(&self, leaf: &str) -> Result<Option<TaskState>, String>;
    /// Creates or replaces the task `leaf`.
    fn write(&self, leaf: &str, task: &TaskState) -> Result<(), String>;
    /// Deletes the task `leaf`.
    fn delete(&self, leaf: &str) -> Result<(), String>;
}

/// Deletes every task that is not limited to one user, then writes every `(leaf, task)`
/// pair. `user_of` names the one user an access list admits, or `None` when it is not
/// limited to one; each written task must keep the user it was given.
///
/// Every earlier task is read first; nothing is changed when one cannot be read, and
/// nothing is written when an open task cannot be deleted. After that, the first
/// failure stops the run and puts the earlier tasks back. The error holds that failure,
/// then one line per task that could not be put back.
pub(super) fn replace_all(
    store: &impl TaskStore,
    tasks: &[(String, TaskState)],
    user_of: impl Fn(&str) -> Option<String>,
) -> Result<(), Vec<String>> {
    delete_open(store, &user_of)?;
    let before = tasks
        .iter()
        .map(|(leaf, _)| store.read(leaf))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|failure| vec![failure])?;
    for (index, (leaf, task)) in tasks.iter().enumerate() {
        let Err(failure) = write_checked(store, leaf, task, &user_of) else {
            continue;
        };
        let mut failures = vec![failure];
        for ((leaf, _), earlier) in tasks.iter().zip(&before).take(index + 1).rev() {
            if let Err(failure) = put_back(store, leaf, earlier.as_ref(), &user_of) {
                failures.push(failure);
            }
        }
        return Err(failures);
    }
    Ok(())
}

/// Deletes every task whose access list is not limited to one user. All of them are
/// read before the first is deleted, and every refusal is reported.
fn delete_open(
    store: &impl TaskStore,
    user_of: impl Fn(&str) -> Option<String>,
) -> Result<(), Vec<String>> {
    let mut open = Vec::new();
    for leaf in store.leaves().map_err(|failure| vec![failure])? {
        let task = store.read(&leaf).map_err(|failure| vec![failure])?;
        if task.is_some_and(|task| user_of(&task.dacl).is_none()) {
            open.push(leaf);
        }
    }
    let failures: Vec<String> = open
        .iter()
        .filter_map(|leaf| store.delete(leaf).err())
        .map(|failure| format!("not limited to one user, not deleted: {failure}"))
        .collect();
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures)
    }
}

/// Writes `task`, then reads it again: it must admit the one user it was given.
fn write_checked(
    store: &impl TaskStore,
    leaf: &str,
    task: &TaskState,
    user_of: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    store.write(leaf, task)?;
    let user = user_of(&task.dacl);
    match store.read(leaf)? {
        Some(kept) if user.is_some() && user_of(&kept.dacl) == user => Ok(()),
        _ => Err(format!("{leaf}: Windows did not keep the task permissions")),
    }
}

/// Makes `leaf` what it was before. A task that is still unchanged is left alone.
/// One that was changed and cannot be restored is deleted, so no task stays with an
/// access list nobody checked; the app then asks for the permission again.
fn put_back(
    store: &impl TaskStore,
    leaf: &str,
    earlier: Option<&TaskState>,
    user_of: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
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
    let Err(failure) = write_checked(store, leaf, earlier, user_of) else {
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
    /// that change nothing and fail, `widened` those that keep another access list.
    #[derive(Default)]
    struct Folder {
        tasks: RefCell<BTreeMap<String, TaskState>>,
        writes: Cell<usize>,
        refused: Vec<usize>,
        widened: Vec<usize>,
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
        fn leaves(&self) -> Result<Vec<String>, String> {
            Ok(self.tasks.borrow().keys().cloned().collect())
        }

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
            if self.widened.contains(&self.writes.get()) {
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
        replace_all(folder, &wanted(), |dacl| {
            (dacl != "everyone").then(|| dacl.to_owned())
        })
    }

    /// An earlier pair, and the task of a camera that is not connected now, all open to
    /// everyone.
    fn with_open_tasks() -> Folder {
        let folder = Folder::default();
        for leaf in [OFF, ON, "off-2"] {
            let open = state("old", "everyone");
            folder.tasks.borrow_mut().insert(leaf.to_owned(), open);
        }
        folder
    }

    #[test]
    fn tasks_open_to_everyone_are_deleted_even_for_an_unplugged_camera() {
        let folder = with_open_tasks();
        assert_eq!(replace(&folder), Ok(()));
        assert_eq!(*folder.tasks.borrow(), wanted().into_iter().collect());
    }

    #[test]
    fn tasks_open_to_everyone_are_never_put_back() {
        let folder = Folder {
            refused: vec![2],
            ..with_open_tasks()
        };
        assert_eq!(replace(&folder), Err(vec!["on-1: refused".to_owned()]));
        assert!(folder.tasks.borrow().is_empty());
    }

    #[test]
    fn nothing_is_written_when_an_open_task_cannot_be_deleted() {
        let folder = Folder {
            delete_refused: true,
            ..with_open_tasks()
        };
        let failures = replace(&folder).expect_err("the open tasks are still there");
        assert_eq!(failures.len(), 3);
        assert_eq!(folder.writes.get(), 0);
    }

    #[test]
    fn a_task_limited_to_another_user_stays() {
        let folder = Folder::default();
        let theirs = state("other camera", "theirs");
        folder
            .tasks
            .borrow_mut()
            .insert("off-2".to_owned(), theirs.clone());
        assert_eq!(replace(&folder), Ok(()));
        assert_eq!(folder.tasks.borrow().get("off-2"), Some(&theirs));
    }

    /// The first task is replaced, the second is refused, and Windows opens the first
    /// one while it is restored.
    #[test]
    fn a_restored_task_that_is_open_to_others_is_deleted_and_reported() {
        let folder = Folder {
            refused: vec![2],
            widened: vec![3],
            ..Folder::with_earlier_pair()
        };
        assert_eq!(
            replace(&folder),
            Err(vec![
                "on-1: refused".to_owned(),
                "not restored, deleted instead: off-1: Windows did not keep the task permissions"
                    .to_owned(),
            ])
        );
        assert_eq!(folder.tasks.borrow().keys().collect::<Vec<_>>(), vec![ON]);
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
            widened: vec![2],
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
