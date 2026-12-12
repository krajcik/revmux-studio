use objc2_app_kit::NSView;
use objc2_foundation::NSRect;

#[derive(Debug, Default, Clone)]
pub struct Point {
    pub label: String,
    pub tooltip: String,
    pub count: usize,
    pub mean: f64,
    pub median: f64,
}

pub fn draw(_parent: &NSView, _frame: NSRect, _points: &[Point], _format: fn(f64) -> String) {}
