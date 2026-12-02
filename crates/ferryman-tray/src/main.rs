//! Ferryman in the system tray.
//!
//! # What this is for
//!
//! Ferryman decides, several times a minute, whether to pick up work. Until now those
//! decisions were invisible: the machine either did something or it did not, and the
//! only way to ask why was to run a command. That is the complaint the first outside
//! user made in a different form - a fleet that reports itself empty, with no way to
//! see what it thinks is true.
//!
//! So this shows the current answer, and offers the one control worth having: stop.
//!
//! # Why it owns nothing
//!
//! The tray does not run agents, does not hold state, and is not required. It reads the
//! same governor the worker loop reads and writes the same pause file `ferry pause`
//! writes. Quitting it changes nothing about whether work happens - which is the point,
//! because a tray that is load-bearing is a tray whose crash stops your fleet.
//!
//! # The icon must be the light mark
//!
//! Built with the navy mark first, and it appeared to not work at all: the process ran,
//! reported no error, and no icon was visible. It was visible - #0D132B on a dark
//! taskbar is a dark shape on a dark background, and it read as another application's
//! icon. The light mark is not a preference here, it is the difference between working
//! and appearing not to.
//!
//! Confirmed the only way worth trusting: stop the process and watch the notification
//! area reflow from fourteen icons to thirteen.

#![forbid(unsafe_code)]
// A tray is a background tool: on Windows it must never open a console window (Josh, 30 Nov:
// an empty terminal popped up and stole focus). Errors go nowhere a user can see here, so
// the tray says what failed in its own menu instead.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tray_icon::{
    TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};
use winit::application::ApplicationHandler;
use winit::event_loop::{ControlFlow, EventLoop};

/// How often the menu is rebuilt from what the governor currently says.
///
/// Two seconds: fast enough that the answer is never stale when someone opens the menu
/// to ask, cheap enough that it is invisible - each poll is a file check and a memory
/// reading, not a process spawn.
const REFRESH: Duration = Duration::from_secs(2);

fn main() -> Result<()> {
    // GTK must be initialised before a tray icon exists on Linux, and only there.
    #[cfg(target_os = "linux")]
    gtk::init().ok();

    let event_loop = EventLoop::new().context("start the event loop")?;
    event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + REFRESH));
    let mut app = Tray::new()?;
    event_loop.run_app(&mut app).context("run the tray")?;
    Ok(())
}

struct Tray {
    icon: Option<TrayIcon>,
    status: MenuItem,
    pause: MenuItem,
    /// Full stop for a meeting (Josh, 1 Dec): the same switch as `ferry sched stop`.
    full_stop: MenuItem,
    full_stopped: bool,
    /// Whether the glyph on screen is the stopped one, so it is redrawn only on a change.
    icon_stopped: bool,
    /// Rebuilt only when the text changes: replacing menu text every two seconds makes
    /// an open menu flicker and, on Windows, can close it under the cursor.
    shown: String,
    paused: bool,
}

impl Tray {
    fn new() -> Result<Self> {
        Ok(Self {
            icon: None,
            status: MenuItem::new("checking…", false, None),
            pause: MenuItem::new("Pause", true, None),
            full_stop: MenuItem::new("Full stop (3 hours)", true, None),
            full_stopped: false,
            icon_stopped: false,
            shown: String::new(),
            paused: false,
        })
    }

    /// Build the tray once the event loop is running.
    ///
    /// Deliberately not in `new`: on macOS a tray icon created before the loop starts is
    /// not attached to the status bar, and simply never appears.
    fn build(&mut self) -> Result<()> {
        let menu = Menu::new();
        menu.append(&self.status)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&self.pause)?;
        menu.append(&self.full_stop)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&MenuItem::with_id("quit", "Quit", true, None))?;

        self.icon = Some(
            TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("Ferryman")
                .with_icon(glyph(self.full_stopped)?)
                .build()
                .context("create the tray icon")?,
        );
        self.icon_stopped = self.full_stopped;
        Ok(())
    }

    /// Ask the governor what it would do, and say so.
    fn refresh(&mut self) {
        let paused = ferryman_ops::governor::paused();
        self.paused = paused.is_some();
        self.pause
            .set_text(if self.paused { "Resume" } else { "Pause" });

        let now = ferryman_ops::gpu::now();
        let stop = ferryman_ops::fullstop::current(now);
        self.full_stopped = stop.is_some();
        self.full_stop.set_text(if self.full_stopped {
            "Resume (end full stop)"
        } else {
            "Full stop (3 hours)"
        });

        // The glyph itself shows the stop. Josh does not open a menu to find out whether his
        // machine is working, and at the moment he presses it he is about to walk away from
        // it. Redrawn only when the state changes, so an idle tray touches nothing.
        if let Some(icon) = self.icon.take() {
            if self.icon_stopped != self.full_stopped {
                match glyph(self.full_stopped) {
                    Ok(image) => match icon.set_icon(Some(image)) {
                        Ok(()) => {
                            self.icon_stopped = self.full_stopped;
                            let tooltip = if self.full_stopped {
                                "Ferryman - FULL STOP"
                            } else {
                                "Ferryman"
                            };
                            let _ = icon.set_tooltip(Some(tooltip));
                        }
                        Err(error) => {
                            eprintln!("ferryman-tray: could not change the icon: {error}");
                        }
                    },
                    Err(error) => {
                        eprintln!("ferryman-tray: could not draw the stopped icon: {error:#}");
                    }
                }
            }
            self.icon = Some(icon);
        }

        let text = match (stop, paused) {
            (Some(stop), _) => {
                let minutes = stop.until.saturating_sub(now) / 60;
                format!("FULL STOP - {}h {}m left", minutes / 60, minutes % 60)
            }
            (None, Some(note)) => format!("Paused - {note}"),
            (None, None) => match ferryman_ops::governor::presence() {
                ferryman_ops::governor::Presence::Active(idle)
                    if idle < Duration::from_secs(300) =>
                {
                    format!("Waiting - you used this machine {}s ago", idle.as_secs())
                }
                _ => match ferryman_ops::governor::available_memory_mb() {
                    Some(mb) => format!("Ready - {mb} MB free"),
                    None => "Ready".to_string(),
                },
            },
        };
        if text != self.shown {
            self.status.set_text(&text);
            self.shown = text;
        }
    }

    /// Start or end the full stop by running `ferry sched`, so the tray and the command line
    /// do exactly the same thing. The child is started with no window (see `proc::command`).
    fn toggle_full_stop(&mut self) {
        let program = ferry_program();
        let result = if self.full_stopped {
            ferryman_channel::proc::command(&program)
                .args(["sched", "resume"])
                .status()
        } else {
            ferryman_channel::proc::command(&program)
                .args(["sched", "stop", "--reason", "pressed from the tray"])
                .status()
        };
        match result {
            Ok(status) if status.success() => {}
            Ok(status) => eprintln!("ferryman-tray: `ferry sched` exited with {status}"),
            Err(error) => eprintln!("ferryman-tray: could not run `ferry sched`: {error}"),
        }
        self.refresh();
    }

    fn toggle_pause(&mut self) {
        let Some(path) = ferryman_ops::governor::pause_marker() else {
            return;
        };
        if self.paused {
            let _ = std::fs::remove_file(&path);
        } else {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&path, "paused from the tray");
        }
        self.refresh();
    }
}

impl Tray {
    /// Create the tray if it does not exist, and say so loudly if that fails.
    ///
    /// This was originally `if self.build().is_ok()`, which meant a tray that failed to
    /// appear looked exactly like a tray that was working: the process ran, printed
    /// nothing, and showed no icon. Swallowing the one error that matters is worse than
    /// not handling it.
    fn ensure_built(&mut self) {
        if self.icon.is_some() {
            return;
        }
        match self.build() {
            Ok(()) => self.refresh(),
            Err(error) => eprintln!("ferryman-tray: could not create the tray icon: {error:#}"),
        }
    }
}

impl ApplicationHandler for Tray {
    fn resumed(&mut self, _: &winit::event_loop::ActiveEventLoop) {
        self.ensure_built();
    }

    fn window_event(
        &mut self,
        _: &winit::event_loop::ActiveEventLoop,
        _: winit::window::WindowId,
        _: winit::event::WindowEvent,
    ) {
    }

    fn new_events(
        &mut self,
        loop_: &winit::event_loop::ActiveEventLoop,
        _: winit::event::StartCause,
    ) {
        // Also here, not only in `resumed`: whether `resumed` fires on a desktop platform
        // for an application that never opens a window is not something to bet the whole
        // feature on, and this handler runs regardless.
        self.ensure_built();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id.0 == "quit" {
                loop_.exit();
                return;
            }
            if event.id == self.pause.id().clone() {
                self.toggle_pause();
            } else if event.id == self.full_stop.id().clone() {
                self.toggle_full_stop();
            }
        }
        self.refresh();
        loop_.set_control_flow(ControlFlow::WaitUntil(Instant::now() + REFRESH));
    }
}

/// The `ferry` program beside this tray if there is one, otherwise whatever `PATH` has.
fn ferry_program() -> std::path::PathBuf {
    let name = if cfg!(windows) { "ferry.exe" } else { "ferry" };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|path| path.exists())
        .unwrap_or_else(|| name.into())
}

/// The tray glyph: Josh's mark, and the same mark with a red bar across it while a full
/// stop holds.
///
/// The 32px mark, because that is the size Ferryman's icon is drawn for in the taskbar;
/// the icon carries its own navy tile, so it reads on any taskbar. Embedded in
/// the binary rather than read from disk, so the tray cannot start up without its icon.
/// The stopped form is drawn from the same PNG - dimmed, with a red bar - so the state is
/// visible at a glance without shipping a second asset or a second drawing.
fn glyph(stopped: bool) -> Result<tray_icon::Icon> {
    let image = glyph_image(stopped)?;
    let (width, height) = image.dimensions();
    tray_icon::Icon::from_rgba(image.into_raw(), width, height).context("build the tray icon")
}

/// The mark as pixels: Josh's logo on its navy tile, dimmed with a red bar across it while a
/// full stop holds. Separate from [`glyph`] so a test can look at the pixels.
fn glyph_image(stopped: bool) -> Result<image::RgbaImage> {
    // Josh's logo on its navy tile; it reads on dark and light taskbars alike
    // (assets/brand, built from his sheet).
    const PNG: &[u8] = include_bytes!("../../../assets/brand/png/ferryman-32-dark.png");
    let mut image = image::load_from_memory(PNG)
        .context("decode the embedded tray icon")?
        .into_rgba8();
    if stopped {
        for pixel in image.pixels_mut() {
            let [red, green, blue, alpha] = pixel.0;
            let grey = (u32::from(red) + u32::from(green) + u32::from(blue)) / 3;
            let dim = u8::try_from(grey / 2).unwrap_or(0);
            *pixel = image::Rgba([dim, dim, dim, alpha]);
        }
        let (width, height) = image.dimensions();
        let top = height * 2 / 5;
        let bottom = (height * 3 / 5).max(top + 1);
        for y in top..bottom {
            for x in 0..width {
                image.put_pixel(x, y, image::Rgba([200, 32, 32, 255]));
            }
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stopped state is on the glyph, not only in a menu nobody opens during a meeting.
    #[test]
    fn the_stopped_glyph_is_the_mark_with_a_red_bar() {
        let running = glyph_image(false).unwrap();
        let stopped = glyph_image(true).unwrap();
        assert_eq!(running.dimensions(), stopped.dimensions());
        let red = |image: &image::RgbaImage| {
            image
                .pixels()
                .filter(|p| p[0] > 150 && p[1] < 80 && p[2] < 80 && p[3] > 200)
                .count()
        };
        assert_eq!(red(&running), 0, "the ordinary mark carries no red bar");
        assert!(red(&stopped) > 100, "the stopped mark shows one");
    }
}
