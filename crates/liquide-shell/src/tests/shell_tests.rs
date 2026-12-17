use crate::layout::TilingLayout;
use crate::notification::TrayMenuItem;
use crate::seamless::{TrayIconInfo, TrayMenuEntry};
use crate::shell::Shell;
use crate::window::*;
use liquide_compositor::geometry::Rect;
use liquide_interop::notification::{Notification, Urgency};

#[test]
fn shell_create() {
    let shell = Shell::new(1920.0, 1080.0);
    assert_eq!(shell.window_count(), 0);
    assert_eq!(shell.screen_rect(), Rect::new(0.0, 0.0, 1920.0, 1080.0));
}

#[test]
fn shell_open_window() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::new(100.0, 100.0, 400.0, 300.0));
    assert_eq!(shell.window_count(), 1);
    let w = shell.window(id).unwrap();
    assert_eq!(w.title, "Test");
}

#[test]
fn shell_close_window() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::ZERO);
    let closed = shell.close_window(id).unwrap();
    assert_eq!(closed.id, id);
    assert_eq!(shell.window_count(), 0);
}

#[test]
fn shell_close_not_found() {
    let mut shell = Shell::new(1920.0, 1080.0);
    assert!(shell.close_window(WindowId(999)).is_err());
}

#[test]
fn shell_move_window() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::new(0.0, 0.0, 100.0, 100.0));
    shell.move_window(id, 50.0, 75.0).unwrap();
    let w = shell.window(id).unwrap();
    assert_eq!(w.bounds.x, 50.0);
    assert_eq!(w.bounds.y, 75.0);
}

#[test]
fn shell_resize_window() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::new(0.0, 0.0, 100.0, 100.0));
    shell.resize_window(id, 500.0, 400.0).unwrap();
    let w = shell.window(id).unwrap();
    assert_eq!(w.bounds.width, 500.0);
    assert_eq!(w.bounds.height, 400.0);
}

#[test]
fn shell_minimize_restore() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::new(100.0, 100.0, 400.0, 300.0));
    shell.minimize(id).unwrap();
    assert_eq!(shell.window(id).unwrap().state, WindowState::Minimized);
    assert!(!shell.window(id).unwrap().visible);

    shell.restore(id).unwrap();
    assert_eq!(shell.window(id).unwrap().state, WindowState::Normal);
    assert!(shell.window(id).unwrap().visible);
    assert_eq!(shell.window(id).unwrap().bounds.width, 400.0);
}

#[test]
fn shell_maximize_restore() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let work = shell.work_area();
    let id = shell.open_window("Test", Rect::new(100.0, 100.0, 400.0, 300.0));
    shell.maximize(id).unwrap();
    assert_eq!(shell.window(id).unwrap().state, WindowState::Maximized);
    assert_eq!(shell.window(id).unwrap().bounds.width, work.width);
    assert_eq!(shell.window(id).unwrap().bounds.height, work.height);

    shell.restore(id).unwrap();
    assert_eq!(shell.window(id).unwrap().state, WindowState::Normal);
    assert_eq!(shell.window(id).unwrap().bounds.width, 400.0);
}

#[test]
fn shell_toggle_fullscreen() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::new(100.0, 100.0, 400.0, 300.0));

    shell.toggle_fullscreen(id).unwrap();
    assert_eq!(shell.window(id).unwrap().state, WindowState::Fullscreen);
    assert_eq!(shell.window(id).unwrap().bounds.width, 1920.0);

    shell.toggle_fullscreen(id).unwrap();
    assert_eq!(shell.window(id).unwrap().state, WindowState::Normal);
    assert_eq!(shell.window(id).unwrap().bounds.width, 400.0);
}

#[test]
fn shell_focus() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::ZERO);
    shell.set_focus(id).unwrap();
    assert_eq!(shell.focus_manager().focused(), Some(id));
}

#[test]
fn shell_visible_windows_sorted() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id1 = shell.open_window("A", Rect::ZERO);
    let id2 = shell.open_window("B", Rect::ZERO);
    let id3 = shell.open_window("C", Rect::ZERO);
    shell.window_mut(id1).unwrap().z_order = 10;
    shell.window_mut(id2).unwrap().z_order = 5;
    shell.window_mut(id3).unwrap().z_order = 20;

    let visible = shell.visible_windows();
    assert_eq!(visible.len(), 3);
    assert_eq!(visible[0].id, id2); // z=5
    assert_eq!(visible[1].id, id1); // z=10
    assert_eq!(visible[2].id, id3); // z=20
}

#[test]
fn shell_window_count() {
    let mut shell = Shell::new(1920.0, 1080.0);
    assert_eq!(shell.window_count(), 0);
    shell.open_window("A", Rect::ZERO);
    shell.open_window("B", Rect::ZERO);
    assert_eq!(shell.window_count(), 2);
}

#[test]
fn shell_arrange_floating() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let id = shell.open_window("Test", Rect::new(100.0, 100.0, 400.0, 300.0));
    shell.arrange_windows();
    assert_eq!(shell.window(id).unwrap().bounds.x, 100.0);
}

#[test]
fn shell_arrange_tiling() {
    let mut shell = Shell::new(1000.0, 800.0);
    shell.set_layout(Box::new(TilingLayout::new(10.0, 4)));
    let id1 = shell.open_window("A", Rect::new(0.0, 0.0, 100.0, 100.0));
    let id2 = shell.open_window("B", Rect::new(0.0, 0.0, 100.0, 100.0));
    shell.arrange_windows();

    let w1 = shell.window(id1).unwrap();
    let w2 = shell.window(id2).unwrap();
    assert!(w1.bounds.width > 100.0);
    assert!(w2.bounds.width > 100.0);
}

#[test]
fn shell_resize_screen() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.resize_screen(2560.0, 1440.0);
    assert_eq!(shell.screen_rect(), Rect::new(0.0, 0.0, 2560.0, 1440.0));
}

fn child_by_attr(
    shell: &Shell,
    parent: liquide_dom::NodeId,
    attr: &str,
    value: &str,
) -> liquide_dom::NodeId {
    shell
        .desktop_dom
        .doc
        .children(parent)
        .iter()
        .copied()
        .find(|&child| shell.desktop_dom.doc.get_attribute(child, attr).as_deref() == Some(value))
        .expect("child with matching attribute")
}

fn shell_test_notification(summary: &str) -> Notification {
    Notification {
        id: 0,
        app_name: "test-app".to_string(),
        summary: summary.to_string(),
        body: String::new(),
        icon: None,
        urgency: Urgency::Normal,
        timeout_ms: 0,
        actions: Vec::new(),
    }
}

#[test]
fn shell_sync_dom_reuses_unchanged_notification_nodes() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell
        .notifications
        .notify(shell_test_notification("First"), 1_000)
        .expect("first notification");
    shell
        .notifications
        .notify(shell_test_notification("Second"), 2_000)
        .expect("second notification");

    shell.sync_dom();

    let first = shell
        .desktop_dom
        .doc
        .get_element_by_id("notif-1")
        .expect("first notification node");
    let second = shell
        .desktop_dom
        .doc
        .get_element_by_id("notif-2")
        .expect("second notification node");
    let first_hash = shell
        .desktop_dom
        .doc
        .get_attribute(first, "data-state-hash")
        .expect("notification state hash");

    shell
        .notifications
        .notify(shell_test_notification("Third"), 3_000)
        .expect("third notification");
    shell.sync_dom();

    let area = shell
        .desktop_dom
        .doc
        .get_element_by_id("notification-area")
        .expect("notification area");
    assert_eq!(shell.desktop_dom.doc.children(area).len(), 3);
    assert_eq!(
        shell.desktop_dom.doc.get_element_by_id("notif-1"),
        Some(first)
    );
    assert_eq!(
        shell.desktop_dom.doc.get_element_by_id("notif-2"),
        Some(second)
    );
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get_attribute(first, "data-state-hash")
            .as_deref(),
        Some(first_hash.as_str())
    );
}

#[test]
fn shell_sync_dom_preserves_launcher_overlay_root() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.launcher.open();
    shell.launcher.set_query("term");

    shell.sync_dom();

    let overlay = shell
        .desktop_dom
        .doc
        .get_element_by_id("launcher-overlay")
        .expect("launcher overlay");
    let first_hash = shell
        .desktop_dom
        .doc
        .get_attribute(overlay, "data-state-hash")
        .expect("launcher state hash");

    shell.launcher.set_query("terminal");
    shell.sync_dom();

    assert_eq!(
        shell.desktop_dom.doc.get_element_by_id("launcher-overlay"),
        Some(overlay)
    );
    let next_hash = shell
        .desktop_dom
        .doc
        .get_attribute(overlay, "data-state-hash")
        .expect("launcher updated state hash");
    assert_ne!(first_hash, next_hash);
}

#[test]
fn shell_sync_dom_marks_selected_launcher_item() {
    // t195 teeth: the keyboard-selected result must carry `.selected` in the
    // rendered DOM (previously never wired, so nothing was ever highlighted).
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.launcher.open(); // empty query → full app listing, selection at 0
    shell.sync_dom();

    let items: Vec<_> = shell
        .desktop_dom
        .doc
        .descendants(shell.desktop_dom.doc.root())
        .into_iter()
        .filter(|&n| {
            shell
                .desktop_dom
                .doc
                .get(n)
                .map_or(false, |node| node.tag_name() == "launcher-item")
        })
        .collect();
    assert!(items.len() >= 2, "expected several launcher items");

    let selected: Vec<bool> = items
        .iter()
        .map(|&n| shell.desktop_dom.doc.get(n).unwrap().has_class("selected"))
        .collect();
    assert!(
        selected[0],
        "the first (selected_index 0) item must be marked .selected"
    );
    assert_eq!(
        selected.iter().filter(|&&s| s).count(),
        1,
        "exactly one item may be marked selected"
    );

    // Moving the selection down moves the `.selected` marker.
    shell.launcher.select_next();
    shell.sync_dom();
    let items2: Vec<_> = shell
        .desktop_dom
        .doc
        .descendants(shell.desktop_dom.doc.root())
        .into_iter()
        .filter(|&n| {
            shell
                .desktop_dom
                .doc
                .get(n)
                .map_or(false, |node| node.tag_name() == "launcher-item")
        })
        .collect();
    assert!(
        !shell
            .desktop_dom
            .doc
            .get(items2[0])
            .unwrap()
            .has_class("selected"),
        "after select_next the first item must no longer be selected"
    );
    assert!(
        shell
            .desktop_dom
            .doc
            .get(items2[1])
            .unwrap()
            .has_class("selected"),
        "after select_next the second item must be selected"
    );
}

#[test]
fn shell_sync_dom_renders_launcher_empty_state_on_no_match() {
    // t195 teeth: a query that matches nothing must render the `launcher-empty`
    // node (and NOT a `launcher-results` list), so the UI shows a no-results
    // state instead of a broken blank card.
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.launcher.open();
    shell.launcher.set_query("qqzzx"); // matches no default app, web search off
    shell.sync_dom();

    let doc = &shell.desktop_dom.doc;
    let all = doc.descendants(doc.root());
    let has_empty = all.iter().any(|&n| {
        doc.get(n)
            .map_or(false, |node| node.tag_name() == "launcher-empty")
    });
    let has_results = all.iter().any(|&n| {
        doc.get(n)
            .map_or(false, |node| node.tag_name() == "launcher-results")
    });
    assert!(has_empty, "no-match query must render <launcher-empty>");
    assert!(
        !has_results,
        "no-match query must NOT render a <launcher-results> list"
    );

    // The empty node carries the no-results message including the query.
    let empty = all
        .iter()
        .find(|&&n| {
            doc.get(n)
                .map_or(false, |node| node.tag_name() == "launcher-empty")
        })
        .copied()
        .expect("launcher-empty node");
    let text_node = doc.children(empty)[0];
    let text = doc.get(text_node).unwrap().text_content().unwrap_or("");
    assert!(
        text.contains("qqzzx"),
        "empty-state text must mention the query, got {text:?}"
    );

    // Conversely, a matching query renders results and no empty node.
    shell.launcher.set_query("terminal");
    shell.sync_dom();
    let doc = &shell.desktop_dom.doc;
    let all = doc.descendants(doc.root());
    assert!(
        all.iter().any(|&n| doc
            .get(n)
            .map_or(false, |node| node.tag_name() == "launcher-results")),
        "a matching query must render <launcher-results>"
    );
    assert!(
        !all.iter().any(|&n| doc
            .get(n)
            .map_or(false, |node| node.tag_name() == "launcher-empty")),
        "a matching query must NOT render <launcher-empty>"
    );
}

#[test]
fn shell_sync_dom_formats_clock_from_status_bar_model() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.status_bar.set_clock_offset_minutes(60);
    shell.status_bar.set_clock_show_seconds(true);
    shell
        .status_bar
        .update_clock((13_u64 * 3600 + 5 * 60 + 9) * 1_000_000);

    shell.sync_dom();

    let center_slot = shell
        .desktop_dom
        .doc
        .get_element_by_id("statusbar-slot-center")
        .expect("center slot");
    let item = shell.desktop_dom.doc.children(center_slot)[0];
    let text = shell.desktop_dom.doc.children(item)[0];
    assert_eq!(
        shell.desktop_dom.doc.get(text).unwrap().text_content(),
        Some("14:05:09")
    );
}

#[test]
fn shell_clock_tick_patches_text_in_place_without_rebuilding_statusbar() {
    // A once-per-minute clock change must NOT tear down and reparse the whole
    // status-bar subtree (t68-perf cause #3a). The statusbar element and every
    // item node must keep their identity; only the clock's text node content
    // changes. This keeps the pipeline fast path alive and avoids re-requesting
    // glyphs for the unchanged chrome.
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.status_bar.set_clock_offset_minutes(0);
    shell.status_bar.set_clock_show_seconds(false);
    shell.status_bar.update_clock(13 * 3600 * 1_000_000);
    shell.sync_dom();

    let statusbar = shell
        .desktop_dom
        .doc
        .get_element_by_id("shell-statusbar")
        .expect("statusbar element");
    let center_slot = shell
        .desktop_dom
        .doc
        .get_element_by_id("statusbar-slot-center")
        .expect("center slot");
    // Capture identities of the whole statusbar subtree before the tick.
    let statusbar_children_before: Vec<liquide_dom::NodeId> =
        shell.desktop_dom.doc.children(statusbar).to_vec();
    let clock_item = shell.desktop_dom.doc.children(center_slot)[0];
    let clock_text = shell.desktop_dom.doc.children(clock_item)[0];
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get(clock_text)
            .unwrap()
            .text_content(),
        Some("13:00")
    );

    // Advance to the next minute.
    shell.status_bar.update_clock((13 * 3600 + 60) * 1_000_000);
    shell.sync_dom();

    // The statusbar element, its children, the clock item and the clock text
    // node must all be the SAME nodes (in-place patch, not rebuild).
    assert_eq!(
        shell.desktop_dom.doc.get_element_by_id("shell-statusbar"),
        Some(statusbar),
        "statusbar element must not be recreated by a clock tick"
    );
    assert_eq!(
        shell.desktop_dom.doc.children(statusbar).to_vec(),
        statusbar_children_before,
        "statusbar children must keep identity across a clock tick"
    );
    let clock_item_after = shell.desktop_dom.doc.children(center_slot)[0];
    assert_eq!(
        clock_item_after, clock_item,
        "clock item node must not be recreated"
    );
    let clock_text_after = shell.desktop_dom.doc.children(clock_item_after)[0];
    assert_eq!(
        clock_text_after, clock_text,
        "clock text node must be patched in place, not recreated"
    );
    // ...and its content actually updated.
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get(clock_text_after)
            .unwrap()
            .text_content(),
        Some("13:01")
    );
}

#[test]
fn shell_statusbar_structural_change_still_rebuilds() {
    // Correctness guard: when the structure actually changes (an item appears),
    // the in-place patch must decline and the subtree must rebuild so the new
    // node is present.
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.status_bar.update_clock(0);
    shell.sync_dom();

    let center_slot = shell
        .desktop_dom
        .doc
        .get_element_by_id("statusbar-slot-center")
        .expect("center slot");
    let before = shell.desktop_dom.doc.children(center_slot).len();

    // Add a custom center item → one more child → structural change.
    shell.status_bar.add_item(liquide_statusbar::StatusBarItem {
        id: "custom-extra".to_string(),
        kind: liquide_statusbar::StatusBarItemKind::Custom {
            plugin_id: "test".to_string(),
            content: "EXTRA".to_string(),
        },
        slot: liquide_statusbar::StatusBarSlot::Center,
        visible: true,
        cached: false,
        last_update_us: 0,
    });
    shell.sync_dom();

    // Re-fetch the center slot: a structural change rebuilds the statusbar
    // subtree, so the old slot node id may have been replaced.
    let center_slot_after = shell
        .desktop_dom
        .doc
        .get_element_by_id("statusbar-slot-center")
        .expect("center slot after rebuild");
    let after = shell.desktop_dom.doc.children(center_slot_after).len();
    assert_eq!(
        after,
        before + 1,
        "a new status-bar item must appear (structural change rebuilds)"
    );
}

#[test]
fn shell_sync_dom_hides_branding_when_app_menu_is_disabled() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.config.status_bar.show_app_menu = false;
    shell.status_bar = liquide_statusbar::ShellStatusBar::new(shell.config.status_bar.clone());

    shell.sync_dom();

    assert!(shell.desktop_dom.doc.get_element_by_id("logo").is_none());
}

#[test]
fn shell_sync_dom_renders_dock_focus_attention_and_badges() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.dock.set_badge("com.liquide.files", 5);
    shell.dock.set_needs_attention("com.liquide.terminal", true);

    let focused = shell.open_window("Browser", Rect::new(120.0, 160.0, 480.0, 320.0));
    shell.window_mut(focused).unwrap().app_id = "com.liquide.browser".into();
    shell.set_focus(focused).unwrap();

    shell.sync_dom();

    let dock = shell
        .desktop_dom
        .doc
        .get_element_by_id("shell-dock")
        .expect("dock node");
    let files = child_by_attr(&shell, dock, "data-app-id", "com.liquide.files");
    let browser = child_by_attr(&shell, dock, "data-app-id", "com.liquide.browser");
    let terminal = child_by_attr(&shell, dock, "data-app-id", "com.liquide.terminal");

    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get_attribute(files, "data-badge")
            .as_deref(),
        Some("5")
    );
    assert!(
        shell
            .desktop_dom
            .doc
            .get(browser)
            .unwrap()
            .has_class("focused")
    );
    assert!(
        shell
            .desktop_dom
            .doc
            .get(terminal)
            .unwrap()
            .has_class("needs-attention")
    );

    let badge = shell
        .desktop_dom
        .doc
        .children(files)
        .iter()
        .copied()
        .find(|&child| shell.desktop_dom.doc.get(child).unwrap().tag_name() == "dock-badge")
        .expect("dock badge");
    let badge_text = shell.desktop_dom.doc.children(badge)[0];
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get(badge_text)
            .unwrap()
            .text_content(),
        Some("5")
    );
}

#[test]
fn shell_sync_dom_renders_live_tray_items() {
    let mut shell = Shell::new(1920.0, 1080.0);
    let notification_id = shell
        .notifications
        .add_tray_icon("Mail", "Unread mail", "mail-icon", 0);
    shell
        .notifications
        .update_tray_icon(notification_id, None, None, Some(Some("3")), 1);
    shell.notifications.set_tray_menu(
        notification_id,
        vec![TrayMenuItem::new("open", "Open Inbox")],
    );
    shell.seamless.add_tray_icon(TrayIconInfo {
        item_id: "remote-app".into(),
        app_id: "remote.app".into(),
        icon_data: vec![0x89, 0x50, 0x4E, 0x47],
        tooltip: "Remote tray icon".into(),
        menu_items: vec![TrayMenuEntry {
            id: "show".into(),
            label: "Show".into(),
            enabled: true,
            separator: false,
        }],
    });

    shell.sync_dom();

    let tray = shell
        .desktop_dom
        .doc
        .get_element_by_id("tray")
        .expect("tray node");
    let children = shell.desktop_dom.doc.children(tray);
    assert_eq!(children.len(), 2);

    let notification_item = child_by_attr(&shell, tray, "data-source", "notification");
    let seamless_item = child_by_attr(&shell, tray, "data-source", "seamless");

    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get_attribute(notification_item, "data-label")
            .as_deref(),
        Some("Mail")
    );
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get_attribute(notification_item, "data-has-menu")
            .as_deref(),
        Some("true")
    );
    let notification_badge = shell
        .desktop_dom
        .doc
        .children(notification_item)
        .iter()
        .copied()
        .find(|&child| shell.desktop_dom.doc.get(child).unwrap().tag_name() == "status-tray-badge")
        .expect("notification badge");
    let badge_text = shell.desktop_dom.doc.children(notification_badge)[0];
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get(badge_text)
            .unwrap()
            .text_content(),
        Some("3")
    );
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get_attribute(seamless_item, "data-label")
            .as_deref(),
        Some("remote.app")
    );
    assert_eq!(
        shell
            .desktop_dom
            .doc
            .get_attribute(seamless_item, "data-has-icon-data")
            .as_deref(),
        Some("true")
    );
}

// ── t57-fG feature 1: double-click titlebar -> maximize ──────────────

mod fg_double_click {
    use super::*;
    use liquide_input::mouse::{ButtonState, MouseButton, MouseEvent};
    use liquide_platform::event_loop::PlatformEvent;
    use liquide_platform::window_host::NativeWindowHandle;

    fn press(x: f32, y: f32) -> PlatformEvent {
        PlatformEvent::MouseInput {
            handle: NativeWindowHandle(0),
            event: MouseEvent::Button {
                button: MouseButton::Left,
                state: ButtonState::Pressed,
                x,
                y,
            },
        }
    }

    fn release(x: f32, y: f32) -> PlatformEvent {
        PlatformEvent::MouseInput {
            handle: NativeWindowHandle(0),
            event: MouseEvent::Button {
                button: MouseButton::Left,
                state: ButtonState::Released,
                x,
                y,
            },
        }
    }

    /// Two quick title-bar clicks maximize the window (not a zero-length drag).
    #[test]
    fn double_click_titlebar_maximizes() {
        let mut shell = Shell::new(1280.0, 720.0);
        let id = shell.open_window("W", Rect::new(200.0, 200.0, 400.0, 300.0));
        let _ = shell.set_focus(id);
        assert_eq!(shell.window(id).unwrap().state, WindowState::Normal);

        // Title-bar y just inside the top edge.
        let (tx, ty) = (260.0, 206.0);
        shell.handle_platform_event(&press(tx, ty));
        shell.handle_platform_event(&release(tx, ty));
        shell.handle_platform_event(&press(tx, ty));
        shell.handle_platform_event(&release(tx, ty));

        assert_eq!(
            shell.window(id).unwrap().state,
            WindowState::Maximized,
            "double-click on the title bar should maximize"
        );
    }

    /// A second double-click restores the window (toggle behavior).
    #[test]
    fn second_double_click_restores() {
        let mut shell = Shell::new(1280.0, 720.0);
        let id = shell.open_window("W", Rect::new(200.0, 200.0, 400.0, 300.0));
        let _ = shell.set_focus(id);
        let (tx, ty) = (260.0, 206.0);

        for _ in 0..2 {
            shell.handle_platform_event(&press(tx, ty));
            shell.handle_platform_event(&release(tx, ty));
        }
        assert_eq!(shell.window(id).unwrap().state, WindowState::Maximized);

        // The window is now maximized to the work area; its title bar moved to
        // the top of the work area, so double-click there to restore.
        let mb = shell.window(id).unwrap().bounds;
        let (mx, my) = (mb.x + mb.width / 2.0, mb.y + 6.0);
        for _ in 0..2 {
            shell.handle_platform_event(&press(mx, my));
            shell.handle_platform_event(&release(mx, my));
        }
        assert_eq!(
            shell.window(id).unwrap().state,
            WindowState::Normal,
            "a second double-click should restore the window"
        );
    }

    /// A single title-bar press still starts a move drag (no regression).
    #[test]
    fn single_titlebar_press_starts_drag() {
        let mut shell = Shell::new(1280.0, 720.0);
        let id = shell.open_window("W", Rect::new(200.0, 200.0, 400.0, 300.0));
        let _ = shell.set_focus(id);
        shell.handle_platform_event(&press(260.0, 206.0));
        assert!(shell.is_dragging(), "a single title-bar press should drag");
        assert_eq!(shell.window(id).unwrap().state, WindowState::Normal);
    }
}

// ── t57-fG feature 2: keyboard text -> focused window buffer ──────────

mod fg_text_input {
    use super::*;
    use liquide_input::keyboard::{KeyCode, KeyEvent, KeyState, Modifiers};
    use liquide_platform::event_loop::PlatformEvent;
    use liquide_platform::window_host::NativeWindowHandle;

    fn type_key(key: KeyCode, modifiers: Modifiers) -> PlatformEvent {
        PlatformEvent::KeyInput {
            handle: NativeWindowHandle(0),
            event: KeyEvent {
                key,
                state: KeyState::Pressed,
                modifiers,
                scancode: 0,
                timestamp_us: 0,
            },
        }
    }

    /// Plain printable keys are routed into the focused window's text buffer and
    /// surfaced through the read-only accessor.
    #[test]
    fn typed_text_reaches_focused_window_buffer() {
        let mut shell = Shell::new(1280.0, 720.0);
        let id = shell.open_window("W", Rect::new(200.0, 200.0, 400.0, 300.0));
        let _ = shell.set_focus(id);
        assert_eq!(shell.focused_app_text(), None);

        for key in [KeyCode::H, KeyCode::I] {
            shell.handle_platform_event(&type_key(key, Modifiers::new()));
        }

        assert_eq!(shell.focused_app_text(), Some("hi"));
        assert_eq!(shell.window_text_input(id), Some("hi"));
    }

    /// Command-modified keys (ctrl/alt/super) are NOT swallowed as text — they
    /// fall through to the shortcut table.
    #[test]
    fn ctrl_keys_do_not_enter_text_buffer() {
        let mut shell = Shell::new(1280.0, 720.0);
        let id = shell.open_window("W", Rect::new(200.0, 200.0, 400.0, 300.0));
        let _ = shell.set_focus(id);

        shell.handle_platform_event(&type_key(KeyCode::C, Modifiers::from_bits(Modifiers::CTRL)));

        assert_eq!(
            shell.window_text_input(id),
            None,
            "ctrl-modified keys must not be captured as text"
        );
    }

    /// With nothing focused, typed text is not captured (no window buffer).
    #[test]
    fn no_focus_no_capture() {
        let mut shell = Shell::new(1280.0, 720.0);
        shell.handle_platform_event(&type_key(KeyCode::A, Modifiers::new()));
        assert_eq!(shell.focused_app_text(), None);
    }

    /// Closing a window drops its typed-text buffer.
    #[test]
    fn closing_window_clears_buffer() {
        let mut shell = Shell::new(1280.0, 720.0);
        let id = shell.open_window("W", Rect::new(200.0, 200.0, 400.0, 300.0));
        let _ = shell.set_focus(id);
        shell.handle_platform_event(&type_key(KeyCode::X, Modifiers::new()));
        assert_eq!(shell.window_text_input(id), Some("x"));
        let _ = shell.close_window(id);
        assert_eq!(shell.window_text_input(id), None);
    }

    fn find_text_node(
        node: &liquide_compositor::scene::SceneNode,
        needle: &str,
    ) -> Option<liquide_compositor::geometry::Rect> {
        if let liquide_compositor::scene::SceneNodeKind::Text { text, .. } = &node.kind {
            if text == needle {
                return Some(node.properties.bounds);
            }
        }
        node.children.iter().find_map(|c| find_text_node(c, needle))
    }

    /// The typed text PAINTS as a Text node inside the focused window's body,
    /// in the same region the e5 `keyboard_into_text_field_reaches_app_and_paints`
    /// scenario crops (a Files window opened over the desktop centre). This is
    /// the pixel half of feature 2's acceptance.
    #[test]
    fn typed_text_paints_in_focused_files_window_field() {
        let mut shell = Shell::new(1280.0, 720.0);
        shell.cursor_blink_on = true;
        shell.cursor_blink_time_us = u64::MAX;
        // Mirror the e5 scenario: open the Files app (first dock item) window.
        let id = shell.open_fixture_app_window("com.liquide.files");
        let _ = shell.set_focus(id);
        for key in [KeyCode::H, KeyCode::E, KeyCode::L, KeyCode::L, KeyCode::O] {
            shell.handle_platform_event(&type_key(key, Modifiers::new()));
        }
        assert_eq!(shell.window_text_input(id), Some("hello"));

        let scene = shell.build_scene();
        let bounds = find_text_node(&scene, "hello")
            .expect("typed text should paint as a Text node in the window body");

        // The e5 field crop is (540, 360, 200, 40). The painted text must
        // horizontally and vertically overlap that crop so glyphs land in it.
        let crop = liquide_compositor::geometry::Rect::new(540.0, 360.0, 200.0, 40.0);
        let overlaps_x = bounds.x < crop.x + crop.width && bounds.x + bounds.width > crop.x;
        let overlaps_y = bounds.y < crop.y + crop.height && bounds.y + bounds.height > crop.y;
        assert!(
            overlaps_x && overlaps_y,
            "typed text node {bounds:?} does not overlap the e5 field crop {crop:?}"
        );
    }
}
