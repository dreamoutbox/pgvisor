use std::collections::HashMap;

use crate::backup::WalSegmentName;

#[test]
fn test_parse_valid_wal_segment_names() {
    let seg = WalSegmentName::parse("000000010000000000000005").unwrap();
    assert_eq!(seg.timeline, 1);
    assert_eq!(seg.log_id, 0);
    assert_eq!(seg.seg_id, 5);
    assert_eq!(seg.lsn_position(), (0, 5));

    let seg_upper = WalSegmentName::parse("0000000A00000010000000FF").unwrap();
    assert_eq!(seg_upper.timeline, 10);
    assert_eq!(seg_upper.log_id, 16);
    assert_eq!(seg_upper.seg_id, 255);
}

#[test]
fn test_parse_rejects_non_wal_archive_files() {
    assert!(WalSegmentName::parse("00000002.history").is_none());
    assert!(WalSegmentName::parse("000000010000000000000003.00000028.backup").is_none());
    assert!(WalSegmentName::parse("000000010000000000000003.partial").is_none());
    assert!(WalSegmentName::parse("short").is_none());
    assert!(WalSegmentName::parse("00000001000000000000000G").is_none());
    assert!(WalSegmentName::parse("").is_none());
}

#[test]
fn test_is_obsolete_same_timeline() {
    let cutoff = WalSegmentName::parse("000000010000000000000005").unwrap();
    let mut retained = HashMap::new();
    retained.insert(1, (0, 5));

    let older = WalSegmentName::parse("000000010000000000000004").unwrap();
    let equal = WalSegmentName::parse("000000010000000000000005").unwrap();
    let newer = WalSegmentName::parse("000000010000000000000006").unwrap();

    assert!(older.is_obsolete(cutoff, &retained));
    assert!(!equal.is_obsolete(cutoff, &retained));
    assert!(!newer.is_obsolete(cutoff, &retained));
}

#[test]
fn test_is_obsolete_across_timelines() {
    let cutoff = WalSegmentName::parse("000000020000000000000005").unwrap();
    let mut retained = HashMap::new();
    retained.insert(2, (0, 5));

    // Older timeline with lower LSN position -> safe to prune
    let old_tl_old_lsn = WalSegmentName::parse("000000010000000000000003").unwrap();
    assert!(old_tl_old_lsn.is_obsolete(cutoff, &retained));

    // Older timeline with higher/equal LSN position -> keep to avoid removing branched WAL
    let old_tl_high_lsn = WalSegmentName::parse("000000010000000000000006").unwrap();
    assert!(!old_tl_high_lsn.is_obsolete(cutoff, &retained));

    // Newer timeline with lower LSN position -> keep (never prune higher timeline than cutoff)
    let new_tl_low_lsn = WalSegmentName::parse("000000030000000000000002").unwrap();
    assert!(!new_tl_low_lsn.is_obsolete(cutoff, &retained));

    // If a retained snapshot also exists on timeline 1 at seg 2, seg 3 on timeline 1 must be kept
    retained.insert(1, (0, 2));
    assert!(!old_tl_old_lsn.is_obsolete(cutoff, &retained));
    let old_tl_seg1 = WalSegmentName::parse("000000010000000000000001").unwrap();
    assert!(old_tl_seg1.is_obsolete(cutoff, &retained));
}
