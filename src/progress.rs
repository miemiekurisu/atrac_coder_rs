//! Dependency-free progress reporting (terminal bar + machine-readable percent).
//!
//! Two renderers share one monotonic percentage source:
//!
//! * [`ProgressMode::Bar`] redraws a single stderr line with `\r`, which is what
//!   a human at a console expects.
//! * [`ProgressMode::Percent`] emits newline-terminated `Progress: NN%` lines on
//!   stdout.  External drivers such as the foobar2000 command-line encoder scan
//!   the child output line by line for a percentage, so an endless `\r` redraw
//!   never completes a line for them, and a fractional `52.3%` makes a naive
//!   integer scan report the wrong figure.
//! * [`ProgressMode::Off`] prints nothing.
//!
//! This module is CLI presentation only.  It has no counterpart in the frozen
//! Python reference and cannot influence encoded bytes.

use std::fmt::Write as _;
use std::io::stderr;
use std::io::Write as _;
use std::time::{Duration, Instant};

const BAR_WIDTH: usize = 28;
const BAR_THROTTLE: Duration = Duration::from_millis(80);

/// How [`Progress`] renders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProgressMode {
    /// Single `\r`-redrawn bar on stderr (interactive default).
    Bar,
    /// One newline-terminated `Progress: NN%` line per whole percent on stdout.
    Percent,
    /// Same line protocol as [`ProgressMode::Percent`], but on stderr.
    ///
    /// Used by `--decode --stdout`, where stdout carries the audio stream and
    /// any text written there would corrupt it.
    PercentStderr,
    /// Silent.
    Off,
}

impl ProgressMode {
    /// Parse a `--progress` argument value.
    pub fn parse(text: &str) -> Option<ProgressMode> {
        match text.trim().to_ascii_lowercase().as_str() {
            "bar" | "tty" | "ascii" => Some(ProgressMode::Bar),
            "percent" | "pct" | "lines" => Some(ProgressMode::Percent),
            "off" | "none" | "silent" => Some(ProgressMode::Off),
            _ => None,
        }
    }

    /// Bar when attached to a console, percent lines when driven by a parent
    /// process, silent when the user asked for quiet.
    pub fn detect(quiet: bool) -> ProgressMode {
        if quiet {
            ProgressMode::Off
        } else if stdout_is_console() {
            ProgressMode::Bar
        } else {
            ProgressMode::Percent
        }
    }

    /// True for both percentage-line variants.
    pub fn is_percent(self) -> bool {
        matches!(self, ProgressMode::Percent | ProgressMode::PercentStderr)
    }
}

/// True when stdout is a real console rather than a pipe or file.
///
/// `GetConsoleMode` only succeeds for a console screen buffer, so a redirected
/// or piped stdout is reported as `false`, which is exactly what a driving
/// application such as foobar2000 presents to us.
pub fn stdout_is_console() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;

        extern "system" {
            #[link(name = "kernel32")]
            fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        }

        let handle = std::io::stdout().as_raw_handle();
        if handle.is_null() {
            return false;
        }
        let mut modes = 0u32;
        // SAFETY: `handle` comes from the process' own stdout and `modes` is a
        // live u32; GetConsoleMode only writes through that pointer.
        unsafe { GetConsoleMode(handle, &mut modes) != 0 }
    }
    // Non-Windows builds keep the historical bar renderer; override explicitly
    // with `--progress percent` when driving this binary from another program.
    #[cfg(not(windows))]
    {
        true
    }
}

/// Progress reporter for a fixed total of work units.
pub struct Progress {
    total: usize,
    label: String,
    mode: ProgressMode,
    started: Instant,
    last_draw: Instant,
    last_done: usize,
    done: usize,
    extra: String,
    drawn: bool,
    last_percent: i32,
}

impl Progress {
    /// Console-bar constructor kept for interactive call sites.
    pub fn new(total: usize, label: &str, quiet: bool) -> Progress {
        let mode = if quiet {
            ProgressMode::Off
        } else {
            ProgressMode::Bar
        };
        Progress::with_mode(total, label, mode)
    }

    pub fn with_mode(total: usize, label: &str, mode: ProgressMode) -> Progress {
        Progress {
            total,
            label: label.to_string(),
            mode,
            started: Instant::now(),
            last_draw: Instant::now() - BAR_THROTTLE,
            last_done: 0,
            done: 0,
            extra: String::new(),
            drawn: false,
            last_percent: -1,
        }
    }

    pub fn set_total(&mut self, total: usize) {
        self.total = total;
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn mode(&self) -> ProgressMode {
        self.mode
    }

    pub fn set_label(&mut self, label: &str) {
        self.label = label.to_string();
    }

    /// Attach a short trailing status such as `bands=13 bits=1498`.
    pub fn set_extra(&mut self, extra: &str) {
        self.extra = extra.to_string();
    }

    pub fn update(&mut self, done: usize) {
        self.done = done;
        let now = Instant::now();
        let forced = done >= self.total;
        match self.mode {
            ProgressMode::Bar => {
                if !forced && now.duration_since(self.last_draw) < BAR_THROTTLE {
                    return;
                }
                self.draw(now, false);
            }
            ProgressMode::Percent | ProgressMode::PercentStderr => {
                let percent = self.percent(false);
                if percent > self.last_percent {
                    self.emit(percent);
                }
            }
            ProgressMode::Off => {}
        }
    }

    /// Force a redraw even when the throttle window has not elapsed.
    pub fn tick(&mut self, done: usize) {
        self.done = done;
        match self.mode {
            ProgressMode::Bar => self.draw(Instant::now(), false),
            ProgressMode::Percent | ProgressMode::PercentStderr => {
                let percent = self.percent(false);
                if percent > self.last_percent {
                    self.emit(percent);
                }
            }
            ProgressMode::Off => {}
        }
    }

    pub fn finish(&mut self) {
        if self.total > 0 {
            self.done = self.total;
        }
        match self.mode {
            ProgressMode::Bar => {
                self.draw(Instant::now(), true);
                if !self.drawn {
                    let mut out = stderr();
                    let _ = out.write_all(b"\n");
                    let _ = out.flush();
                }
            }
            ProgressMode::Percent | ProgressMode::PercentStderr => self.emit(100),
            ProgressMode::Off => {}
        }
    }

    /// Abandon the display without claiming completion.
    pub fn abort(&mut self) {
        if self.mode == ProgressMode::Bar && self.drawn {
            let mut out = stderr();
            let _ = out.write_all(b"\n");
            let _ = out.flush();
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    #[allow(dead_code)]
    pub fn last_reported(&self) -> usize {
        self.last_done
    }

    /// Whole percent reached, clamped to 0..=100.
    fn percent(&self, final_step: bool) -> i32 {
        if final_step {
            return 100;
        }
        if self.total == 0 {
            return 0;
        }
        let scaled = (self.done as f64 / self.total as f64) * 100.0;
        if !(scaled.is_finite()) || scaled <= 0.0 {
            0
        } else if scaled >= 100.0 {
            100
        } else {
            scaled.floor() as i32
        }
    }

    /// Emit one machine-readable percentage; never goes backwards.
    fn emit(&mut self, percent: i32) {
        if percent <= self.last_percent {
            return;
        }
        self.last_percent = percent;
        match self.mode {
            ProgressMode::Percent => {
                let mut out = std::io::stdout();
                let _ = write!(out, "Progress: {percent}%\n");
                let _ = out.flush();
            }
            ProgressMode::PercentStderr => {
                let mut out = stderr();
                let _ = write!(out, "Progress: {percent}%\n");
                let _ = out.flush();
            }
            ProgressMode::Bar | ProgressMode::Off => {}
        }
    }

    fn draw(&mut self, now: Instant, is_final: bool) {
        self.last_draw = now;
        self.drawn = true;
        if self.mode != ProgressMode::Bar {
            return;
        }
        let done = self.done;
        let total = self.total;
        let ratio = if total > 0 {
            (done as f64 / total as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let filled = (ratio * BAR_WIDTH as f64).floor() as usize;
        let mut bar = String::with_capacity(BAR_WIDTH + 2);
        bar.push('[');
        for index in 0..BAR_WIDTH {
            bar.push(if index < filled { '#' } else { '.' });
        }
        bar.push(']');
        let elapsed = now.duration_since(self.started);
        let seconds = elapsed.as_secs_f64().max(1e-6);
        let rate = done as f64 / seconds;
        let remaining_blocks = total.saturating_sub(done);
        let eta = if rate > 0.001 && !is_final {
            format_hms(Duration::from_secs_f64(remaining_blocks as f64 / rate))
        } else if is_final {
            "00:00:00".to_string()
        } else {
            "--:--:--".to_string()
        };
        let percent = if is_final { 100.0 } else { ratio * 100.0 };
        let mut line = String::with_capacity(128);
        let _ = write!(
            line,
            "\r{label} {bar} {percent:5.1}%  ({done}/{total})  {rate:6.1} blk/s  ETA {eta}",
            label = self.label,
            percent = percent,
            done = done,
            total = total,
            rate = rate,
        );
        if !self.extra.is_empty() {
            let _ = write!(line, "  {}", self.extra);
        }
        if is_final {
            line.push('\n');
        }
        let _ = std::io::stdout().flush();
        let mut out = stderr();
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
        self.last_done = done;
    }
}

/// Render a duration as `HH:MM:SS`.
pub fn format_hms(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}
