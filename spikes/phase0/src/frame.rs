//! Spike: how long frame writes take, and what corner parking looks like.
//! Only touches windows of the pid it is given, and restores them afterwards.

use std::time::{Duration, Instant};

use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID};

use crate::{ax, log};

struct Saved {
    win: CFRetained<AXUIElement>,
    id: u32,
    pos: CGPoint,
    size: CGSize,
}

fn standard_windows(pid: i32) -> Vec<Saved> {
    let app = ax::app(pid, 1.0);
    ax::windows(&app)
        .unwrap_or_default()
        .into_iter()
        .filter(|w| ax::is_standard(w))
        .filter_map(|win| {
            let (pos, size) = (ax::position(&win)?, ax::size(&win)?);
            Some(Saved { id: ax::window_id(&win).unwrap_or(0), win, pos, size })
        })
        .collect()
}

fn restore(saved: &[Saved]) {
    for s in saved {
        ax::set_frame(&s.win, s.pos, s.size);
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Tile every standard window of `pid` into columns, `rounds` times, timing each write.
pub fn latency(pid: i32, rounds: usize) {
    let saved = standard_windows(pid);
    if saved.is_empty() {
        log!("frame: pid {pid} has no standard windows");
        return;
    }
    let enhanced = ax::boolean(&ax::app(pid, 1.0), "AXEnhancedUserInterface");
    log!("frame: app AXEnhancedUserInterface = {enhanced:?}");
    let screen = CGDisplayBounds(CGMainDisplayID());
    let top = 40.0; // below the menu bar on this machine (33 pt); exact value does not matter here
    let n = saved.len() as f64;
    let mut per_window = Vec::new();
    let total = Instant::now();
    for round in 0..rounds {
        // Alternate between two layouts so every write is a real change.
        let width = if round % 2 == 0 { screen.size.width / n } else { screen.size.width / n - 80.0 };
        for (i, s) in saved.iter().enumerate() {
            let t = Instant::now();
            let p = CGPoint::new(i as f64 * width, top);
            let sz = CGSize::new(width, screen.size.height - top - 20.0);
            let errs = ax::set_frame(&s.win, p, sz);
            per_window.push(ms(t));
            if round == rounds - 1 {
                let (got_p, got_s) = (ax::position(&s.win), ax::size(&s.win));
                log!("frame: window {} wanted ({:.0},{:.0} {:.0}x{:.0}) got {:?} {:?} errs {:?}",
                    s.id, p.x, p.y, sz.width, sz.height, got_p, got_s, errs);
            }
        }
    }
    let total = ms(total);
    per_window.sort_by(f64::total_cmp);
    let p50 = per_window[per_window.len() / 2];
    let p95 = per_window[(per_window.len() * 95 / 100).min(per_window.len() - 1)];
    log!("frame: {} windows x {rounds} rounds: total {total:.1} ms, per window p50 {p50:.2} ms p95 {p95:.2} ms max {:.2} ms",
        saved.len(), per_window.last().unwrap());
    std::thread::sleep(Duration::from_millis(500));
    restore(&saved);
    log!("frame: restored");
}

/// Park every standard window of `pid` just past the bottom-right corner,
/// report where macOS actually put it, hold, then restore.
pub fn park(pid: i32, hold_secs: u64, inset: f64) {
    let saved = standard_windows(pid);
    let screen: CGRect = CGDisplayBounds(CGMainDisplayID());
    let corner = CGPoint::new(screen.origin.x + screen.size.width - inset, screen.origin.y + screen.size.height - inset);
    let t = Instant::now();
    for s in &saved {
        let err = ax::set_position(&s.win, corner);
        let got = ax::position(&s.win);
        log!("park: window {} wanted ({:.0},{:.0}) got {:?} err {:?}", s.id, corner.x, corner.y, got, err);
    }
    log!("park: {} windows parked in {:.1} ms; holding {hold_secs}s", saved.len(), ms(t));
    std::thread::sleep(Duration::from_secs(hold_secs));
    let t = Instant::now();
    restore(&saved);
    log!("park: restored in {:.1} ms", ms(t));
}
