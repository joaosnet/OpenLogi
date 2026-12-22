use std::collections::BTreeSet;

use super::{FileRememberedIds, RememberedIds};

fn ids(set: &[&str]) -> BTreeSet<String> {
    set.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn file_memory_round_trips_and_a_missing_file_is_empty() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let memory = FileRememberedIds::new(dir.path().join("state").join("muted.txt"));
    assert!(memory.load().is_empty());
    memory.save(&ids(&["mic-one", "mic-two"]));
    assert_eq!(memory.load(), ids(&["mic-one", "mic-two"]));
    memory.save(&BTreeSet::new());
    assert!(memory.load().is_empty());
}
