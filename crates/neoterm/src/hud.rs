//! Performance HUD statistics and frame metrics.

use std::time::{Duration, Instant};

/// Aggregated performance metrics displayed by the per-window HUD.
pub struct HudStats {
    pub frame_count: u32,
    pub last_update: Instant,
    pub avg_frame_ms: f32,
    pub dirty_pane_count: usize,
    pub atlas_usage_pct: f32,
}

impl HudStats {
    pub fn new() -> Self {
        Self {
            frame_count: 0,
            last_update: Instant::now(),
            avg_frame_ms: 0.0,
            dirty_pane_count: 0,
            atlas_usage_pct: 0.0,
        }
    }

    pub fn update(&mut self, frame_delta: Duration, dirty_count: usize, atlas_usage_pct: f32) {
        self.frame_count += 1;
        self.dirty_pane_count = dirty_count;
        self.atlas_usage_pct = atlas_usage_pct;
        // Simple running average of frame time.
        self.avg_frame_ms = self.avg_frame_ms * 0.9 + frame_delta.as_secs_f32() * 1000.0 * 0.1;
    }

    pub fn frame_time_ms(&self) -> f32 {
        self.avg_frame_ms
    }

    pub fn fps(&self) -> f32 {
        if self.avg_frame_ms > 0.0 {
            1000.0 / self.avg_frame_ms
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_start_with_zeroed_counters() {
        let stats = HudStats::new();
        assert_eq!(stats.frame_count, 0);
        assert_eq!(stats.dirty_pane_count, 0);
        assert_eq!(stats.atlas_usage_pct, 0.0);
        assert_eq!(stats.avg_frame_ms, 0.0);
    }

    #[test]
    fn update_records_frame_metrics() {
        let mut stats = HudStats::new();
        stats.update(Duration::from_millis(16), 0, 0.0);
        assert_eq!(stats.frame_count, 1);
        assert!(stats.avg_frame_ms > 0.0);
        assert!(stats.fps() > 0.0);
    }

    #[test]
    fn update_records_dirty_pane_count() {
        let mut stats = HudStats::new();
        stats.update(Duration::from_millis(10), 3, 0.0);
        assert_eq!(stats.dirty_pane_count, 3);
    }

    #[test]
    fn fps_is_zero_before_first_frame() {
        let stats = HudStats::new();
        assert_eq!(stats.fps(), 0.0);
    }
}
