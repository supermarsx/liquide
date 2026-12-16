//! Native, read-only view shared by the standalone window and compact widget.

use liquide_ui_core::{
    Constraints, Event, EventResponse, LayoutResult, Painter, UiTheme, WidgetId, widget::Widget,
};
use liquide_ui_widgets::TextArea;

use crate::{TaskManagerConfig, TaskManagerLaunchState, TaskManagerRuntime, ui::TabId};

pub(crate) struct LiveTaskManager {
    state: TaskManagerLaunchState,
    runtime: TaskManagerRuntime,
    text: TextArea,
    displayed: String,
}

impl LiveTaskManager {
    pub(crate) fn new(config: TaskManagerConfig, state: TaskManagerLaunchState) -> Self {
        let runtime = TaskManagerRuntime::new_live(config);
        let displayed = if runtime.sampling_available() {
            "Task Manager\nCollecting native process data…"
        } else {
            "Task Manager\nLive process sampling is unavailable."
        }
        .to_string();
        Self {
            state,
            runtime,
            text: TextArea::new().with_text(&displayed).read_only(true),
            displayed,
        }
    }

    fn display_sample(&self) -> String {
        if self.state.active_tab == TabId::Performance {
            let metrics = self.runtime.system_metrics();
            let cpu = match self.runtime.live_cpu_percent() {
                Some(percent) => format!("{percent:.1}%"),
                None if metrics.cpu_ticks.is_some() => "collecting baseline".into(),
                None => "unavailable".into(),
            };
            let mem = if cfg!(target_os = "macos") || metrics.memory_total == 0 {
                "unavailable".into()
            } else {
                format!("{:.1}%", metrics.memory_percent)
            };
            return format!(
                "Task Manager  /  Performance\nCPU: {cpu}\nMemory: {mem}\nProcesses: {}\nRead only",
                self.runtime.process_count(),
            );
        }
        use std::fmt::Write as _;
        let mut out = if self.state.active_tab == TabId::Processes {
            "Task Manager  /  Processes\n".to_string()
        } else {
            format!(
                "Task Manager  /  {} unavailable\nShowing live processes instead.\n",
                self.state.active_tab
            )
        };
        writeln!(
            out,
            "{} processes  |  Read only",
            self.runtime.process_count()
        )
        .unwrap();
        writeln!(out, "   PID      CPU  Process").unwrap();
        for process in self.runtime.sorted_processes() {
            let cpu = if self.runtime.process_cpu_available(process.pid) {
                format!("{:.1}%", process.cpu_percent)
            } else {
                "—".into()
            };
            let name: String = process
                .name
                .chars()
                .filter(|ch| !ch.is_control())
                .take(160)
                .collect();
            writeln!(out, "{:>6}  {:>7}  {name}", process.pid, cpu).unwrap();
        }
        out
    }
}

impl Widget for LiveTaskManager {
    fn id(&self) -> WidgetId {
        self.text.id()
    }
    fn visible(&self) -> bool {
        self.text.visible()
    }
    fn set_visible(&mut self, value: bool) {
        self.text.set_visible(value);
    }
    fn enabled(&self) -> bool {
        self.text.enabled()
    }
    fn set_enabled(&mut self, value: bool) {
        self.text.set_enabled(value);
    }
    fn measure(&self, constraints: &Constraints, theme: &UiTheme) -> LayoutResult {
        self.text.measure(constraints, theme)
    }
    fn layout(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.text.layout(x, y, w, h);
    }
    fn paint(&self, painter: &mut Painter, theme: &UiTheme) {
        self.text.paint(painter, theme);
    }
    fn handle_event(&mut self, event: &Event) -> EventResponse {
        self.text.handle_event(event)
    }
    fn tick(&mut self) -> bool {
        if !self.runtime.poll_live_sample() {
            return false;
        }
        let next = self.display_sample();
        if self.displayed == next {
            return false;
        }
        self.text.set_text(&next);
        self.displayed = next;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    use liquide_platform::NullPlatform;

    use super::*;
    use crate::{TaskManagerLaunchMode, bootstrap_for_mode};

    fn mode_state(mode: TaskManagerLaunchMode) -> TaskManagerLaunchState {
        TaskManagerLaunchState {
            mode,
            active_tab: TabId::Processes,
            summary: String::new(),
        }
    }

    fn wait_pid(view: &mut LiveTaskManager, pid: u32, exists: bool) {
        let until = Instant::now() + Duration::from_secs(8);
        let contains = |view: &LiveTaskManager| {
            view.displayed.lines().any(|line| {
                line.split_whitespace().next().and_then(|s| s.parse().ok()) == Some(pid)
            })
        };
        loop {
            let _ = view.tick();
            if contains(view) == exists {
                return;
            }
            assert!(
                Instant::now() < until,
                "PID {pid} present={exists} not reflected in the view"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn standalone_fixture_process() {
        if std::env::var_os("LIQUIDE_TASK_MANAGER_TEST_CHILD").is_some() {
            std::thread::sleep(Duration::from_secs(20));
        }
    }

    #[test]
    fn both_live_roots_observe_a_process_enter_and_leave_the_native_table() {
        let mut views = [TaskManagerLaunchMode::Window, TaskManagerLaunchMode::Widget]
            .map(|mode| LiveTaskManager::new(TaskManagerConfig::default(), mode_state(mode)));
        for view in &mut views {
            wait_pid(view, std::process::id(), true);
        }
        let mut child = ChildGuard(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "standalone_view::tests::standalone_fixture_process",
                ])
                .env("LIQUIDE_TASK_MANAGER_TEST_CHILD", "1")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let child_pid = child.0.id();
        for view in &mut views {
            wait_pid(view, child_pid, true);
        }
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        for view in &mut views {
            wait_pid(view, child_pid, false);
        }
    }

    #[test]
    fn both_live_roots_rasterize_visible_text_in_the_native_frame() {
        for mode in [TaskManagerLaunchMode::Window, TaskManagerLaunchMode::Widget] {
            let mut view = LiveTaskManager::new(TaskManagerConfig::default(), mode_state(mode));
            wait_pid(&mut view, std::process::id(), true);
            let report = bootstrap_for_mode(mode)
                .with_cpu_rasterizer()
                .with_platform(Box::new(NullPlatform::new()))
                .run_for_frames_with_report(4, move |_| Box::new(view))
                .unwrap();
            let frame = report.last_present.expect("frame reached the platform");
            assert_eq!(frame.width, mode.initial_size().width);
            assert_eq!(frame.height, mode.initial_size().height);
            // The dark text area background alone does not satisfy this gate.
            let lit_glyph_pixels = frame
                .pixels
                .chunks_exact(4)
                .enumerate()
                .filter(|(index, bgra)| {
                    let x = index % frame.width as usize;
                    let y = index / frame.width as usize;
                    (8..160).contains(&x)
                        && (20..76).contains(&y)
                        && bgra[..3].iter().all(|c| *c > 165)
                })
                .count();
            assert!(
                lit_glyph_pixels > 30,
                "{mode:?} did not rasterize its live heading and rows"
            );
        }
    }
}
