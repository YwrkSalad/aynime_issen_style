/// A rectangular region on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl CaptureRegion {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Clamp the region to fit within the given screen dimensions.
    pub fn clamp_to_screen(&self, screen_w: u32, screen_h: u32) -> Self {
        let x = self.x.min(screen_w.saturating_sub(1));
        let y = self.y.min(screen_h.saturating_sub(1));
        let w = self.width.min(screen_w - x);
        let h = self.height.min(screen_h - y);
        Self {
            x,
            y,
            width: w,
            height: h,
        }
    }

}
