use std::collections::HashMap;

/// Parsed 24-character hexadecimal PostgreSQL WAL segment filename (`<timeline><log_id><seg_id>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalSegmentName {
    pub timeline: u32,
    pub log_id: u32,
    pub seg_id: u32,
}

impl WalSegmentName {
    /// Parses a strict 24-hex-character PostgreSQL WAL segment name.
    ///
    /// Returns `None` for non-WAL archive entries such as `.history`, `.backup`, or `.partial` files.
    ///
    /// # Arguments
    /// * `name` - Bare filename (e.g. `"000000010000000000000005"`).
    ///
    /// # Example
    /// ```rust
    /// use pgvisor_core::backup::WalSegmentName;
    ///
    /// let seg = WalSegmentName::parse("00000002000000010000000A").unwrap();
    /// assert_eq!(seg.timeline, 2);
    /// assert_eq!(seg.log_id, 1);
    /// assert_eq!(seg.seg_id, 10);
    /// assert!(WalSegmentName::parse("00000002.history").is_none());
    /// ```
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        if trimmed.len() != 24 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let timeline = u32::from_str_radix(&trimmed[0..8], 16).ok()?;
        let log_id = u32::from_str_radix(&trimmed[8..16], 16).ok()?;
        let seg_id = u32::from_str_radix(&trimmed[16..24], 16).ok()?;
        Some(Self {
            timeline,
            log_id,
            seg_id,
        })
    }

    /// Returns the `(log_id, seg_id)` LSN-order position independent of timeline ID.
    pub fn lsn_position(&self) -> (u32, u32) {
        (self.log_id, self.seg_id)
    }

    /// Determines whether this WAL segment is obsolete and safe to prune given the oldest retained
    /// snapshot cutoff and per-timeline minimum retained `(log_id, seg_id)` positions.
    ///
    /// # Arguments
    /// * `oldest_cutoff` - Parsed `start_wal` of the oldest retained snapshot.
    /// * `retained_by_timeline` - Map from timeline ID to earliest retained `(log_id, seg_id)` on that timeline.
    pub fn is_obsolete(
        &self,
        oldest_cutoff: Self,
        retained_by_timeline: &HashMap<u32, (u32, u32)>,
    ) -> bool {
        if let Some(&min_pos) = retained_by_timeline.get(&self.timeline) {
            return self.lsn_position() < min_pos;
        }
        self.timeline <= oldest_cutoff.timeline
            && self.lsn_position() < oldest_cutoff.lsn_position()
    }
}
