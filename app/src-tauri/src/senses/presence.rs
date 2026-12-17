//! Movement-only camera presence (FR-SENSE-4): the camera's frames are reduced to a tiny
//! luminance grid in memory and the grid is compared with the previous one; no picture is
//! stored, encoded, sent or shown. Presence starts when movement is seen and ends after a
//! long quiet period (90 seconds), so reading at a desk is not mistaken for an empty room
//! too quickly. The previous grid is also replaced on every sample, so nothing accumulates.

/// The coarse luminance grid compared between samples.
pub const GRID_W: usize = 16;
pub const GRID_H: usize = 12;
/// Mean absolute luminance change (0..1) that counts as movement.
pub const MOTION_THRESHOLD: f32 = 0.02;
/// Seconds without movement before presence ends.
pub const ABSENT_AFTER: f64 = 90.0;

#[derive(Default)]
pub struct MotionPresence {
    previous: Option<Vec<f32>>,
    present: bool,
    last_motion: Option<f64>,
}

impl MotionPresence {
    pub fn new() -> MotionPresence {
        MotionPresence::default()
    }

    pub fn present(&self) -> bool {
        self.present
    }

    #[cfg(test)]
    pub fn has_sample(&self) -> bool {
        self.previous.is_some()
    }

    /// Forgets the previous grid and presence; switching the camera off or privacy on calls
    /// this, so the next activation starts fresh.
    pub fn reset(&mut self) {
        self.previous = None;
        self.present = false;
        self.last_motion = None;
    }

    /// Feeds one luminance grid. Returns `Some(on)` only when presence changes. A malformed
    /// grid is ignored rather than read as movement.
    pub fn sample(&mut self, grid: &[f32], now: f64) -> Option<bool> {
        if grid.len() != GRID_W * GRID_H || grid.iter().any(|value| !value.is_finite()) {
            return None;
        }
        let mut changed = None;
        if let Some(previous) = &self.previous {
            let diff = grid.iter().zip(previous).map(|(a, b)| (a - b).abs()).sum::<f32>() / grid.len() as f32;
            if diff >= MOTION_THRESHOLD {
                self.last_motion = Some(now);
                if !self.present {
                    self.present = true;
                    changed = Some(true);
                }
            }
        }
        if self.present && self.last_motion.is_some_and(|at| now - at >= ABSENT_AFTER) {
            self.present = false;
            changed = Some(false);
        }
        self.previous = Some(grid.to_vec());
        changed
    }
}

/// Reduces an RGB frame to the coarse luminance grid kept for motion comparison. The full
/// frame is dropped by the caller immediately after this returns.
pub fn luma_grid(rgb: &[u8], width: u32, height: u32) -> Vec<f32> {
    let mut grid = vec![0.0f32; GRID_W * GRID_H];
    if width == 0 || height == 0 || rgb.len() < (width as usize) * (height as usize) * 3 {
        return grid;
    }
    let mut sums = vec![0.0f32; GRID_W * GRID_H];
    let mut counts = vec![0u32; GRID_W * GRID_H];
    for y in 0..height as usize {
        let gy = (y * GRID_H / height as usize).min(GRID_H - 1);
        for x in 0..width as usize {
            let gx = (x * GRID_W / width as usize).min(GRID_W - 1);
            let i = (y * width as usize + x) * 3;
            let luma = (0.2126 * f32::from(rgb[i]) + 0.7152 * f32::from(rgb[i + 1]) + 0.0722 * f32::from(rgb[i + 2])) / 255.0;
            let cell = gy * GRID_W + gx;
            sums[cell] += luma;
            counts[cell] += 1;
        }
    }
    for (cell, sum) in sums.into_iter().enumerate() {
        if counts[cell] > 0 {
            grid[cell] = sum / counts[cell] as f32;
        }
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid(level: f32) -> Vec<f32> {
        vec![level; GRID_W * GRID_H]
    }

    #[test]
    fn presence_starts_on_movement_and_ends_after_a_long_quiet_spell() {
        let mut detector = MotionPresence::new();
        assert_eq!(detector.sample(&grid(0.2), 0.0), None, "first sample is only the baseline");
        assert!(!detector.present());
        assert_eq!(detector.sample(&grid(0.5), 0.1), Some(true), "a clear change means someone moved");
        assert!(detector.present());
        assert_eq!(detector.sample(&grid(0.5), 1.0), None, "still present");
        assert_eq!(detector.sample(&grid(0.5), 0.1 + ABSENT_AFTER - 0.1), None);
        assert_eq!(detector.sample(&grid(0.5), 0.1 + ABSENT_AFTER), Some(false), "quiet for the hold time ends presence");
        assert_eq!(detector.sample(&grid(0.5), 200.0), None);
    }

    #[test]
    fn tiny_noise_does_not_trigger_presence_and_a_bad_grid_is_ignored() {
        let mut detector = MotionPresence::new();
        assert_eq!(detector.sample(&grid(0.5), 0.0), None);
        assert_eq!(detector.sample(&grid(0.505), 1.0), None);
        assert!(!detector.present());
        assert_eq!(detector.sample(&[0.0; 3], 2.0), None);
        assert_eq!(detector.sample(&vec![f32::NAN; GRID_W * GRID_H], 3.0), None);
        assert_eq!(detector.sample(&grid(0.9), 4.0), Some(true), "a real move after bad samples still works");
    }

    #[test]
    fn reset_forgets_presence_and_the_previous_frame() {
        let mut detector = MotionPresence::new();
        detector.sample(&grid(0.1), 0.0);
        assert_eq!(detector.sample(&grid(0.8), 1.0), Some(true));
        detector.reset();
        assert!(!detector.present());
        assert!(!detector.has_sample());
        assert_eq!(detector.sample(&grid(0.8), 2.0), None, "the first sample after reset is a baseline");
    }

    #[test]
    fn a_frame_reduces_to_a_small_grid_and_a_white_half_differs_from_a_black_half() {
        let (w, h) = (32u32, 24u32);
        let mut dark = vec![0u8; (w * h * 3) as usize];
        let mut bright = vec![0u8; (w * h * 3) as usize];
        // Put light in the right half of the bright frame only.
        for y in 0..h {
            for x in 16..w {
                let i = ((y * w + x) * 3) as usize;
                bright[i] = 255;
                bright[i + 1] = 255;
                bright[i + 2] = 255;
            }
        }
        let a = luma_grid(&dark, w, h);
        let b = luma_grid(&bright, w, h);
        assert_eq!(a.len(), GRID_W * GRID_H);
        assert!(a.iter().all(|v| *v < 0.01));
        assert!(b[0] < 0.01, "left half stays dark");
        assert!(*b.last().unwrap() > 0.99, "right half becomes bright");
        dark.fill(255);
        let all_white = luma_grid(&dark, w, h);
        assert!(all_white.iter().all(|v| (*v - 1.0).abs() < 0.01));
        assert!(luma_grid(&[], 0, 0).iter().all(|v| *v == 0.0));
    }
}
