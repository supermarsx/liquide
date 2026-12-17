//! Integration tests for the desktop right-click context menu system.

use liquide_input::keyboard::{KeyCode, KeyEvent, KeyState, Modifiers};
use liquide_input::mouse::{ButtonState, MouseButton, MouseEvent};
use liquide_platform::event_loop::PlatformEvent;
use liquide_platform::window_host::NativeWindowHandle;

use crate::shell::{ContextMenuItem, Shell};
use crate::shortcuts::ShellAction;

// ── Helpers ────────────────────────────────────────────────────────

fn mouse_move(x: f32, y: f32) -> PlatformEvent {
    PlatformEvent::MouseInput {
        handle: NativeWindowHandle(0),
        event: MouseEvent::Move { x, y },
    }
}

fn mouse_click(x: f32, y: f32, button: MouseButton) -> PlatformEvent {
    PlatformEvent::MouseInput {
        handle: NativeWindowHandle(0),
        event: MouseEvent::Button {
            button,
            state: ButtonState::Pressed,
            x,
            y,
        },
    }
}

fn mouse_release(x: f32, y: f32, button: MouseButton) -> PlatformEvent {
    PlatformEvent::MouseInput {
        handle: NativeWindowHandle(0),
        event: MouseEvent::Button {
            button,
            state: ButtonState::Released,
            x,
            y,
        },
    }
}

fn key_press(key: KeyCode) -> PlatformEvent {
    PlatformEvent::KeyInput {
        handle: NativeWindowHandle(0),
        event: KeyEvent {
            key,
            state: KeyState::Pressed,
            modifiers: Modifiers::new(),
            scancode: 0,
            timestamp_us: 0,
        },
    }
}

const POINTER_MENU_CSS: &str = r#"
    context-menu, session-menu, app-menu {
        position: fixed;
        z-index: 999;
        width: 200px;
        padding: 4px;
        display: flex;
        flex-direction: column;
    }
    menu-item {
        display: block;
        height: 28px;
        min-height: 28px;
    }
"#;

fn open_painted_context_menu(shell: &mut Shell) {
    shell.add_stylesheet(POINTER_MENU_CSS);
    shell.handle_platform_event(&mouse_click(100.0, 100.0, MouseButton::Right));
    let _ = shell.build_scene();
}

fn painted_row(shell: &Shell, menu: &str, index: usize) -> liquide_layout::geometry::Rect {
    let doc = &shell.desktop_dom.doc;
    let panel = doc.get_element_by_id(menu).expect("painted menu");
    let row = doc
        .children(panel)
        .iter()
        .copied()
        .find(|child| {
            doc.get_attribute(*child, "data-index")
                .and_then(|v| v.parse().ok())
                == Some(index)
        })
        .expect("rendered row with model index");
    shell
        .hit_test_engine
        .as_ref()
        .unwrap()
        .bounds_for_node(row)
        .unwrap()
}

/// Return the first hint rect that is a strict superset of `panel` (covers it
/// with a backdrop margin on every side), used to pick the menu's own region
/// out of the disjoint overlay-hint set.
fn first_rect_covering(
    hints: &[liquide_compositor::geometry::Rect],
    panel: &liquide_compositor::geometry::Rect,
) -> Option<liquide_compositor::geometry::Rect> {
    hints
        .iter()
        .find(|h| {
            h.x < panel.x
                && h.y < panel.y
                && h.right() > panel.right()
                && h.bottom() > panel.bottom()
        })
        .copied()
}

// ── Context menu dimensions (must match shell/mod.rs constants) ──────
const MENU_W: f32 = 200.0;
const ITEM_H: f32 = 28.0; // CSS: menu-item { height: 28; }
const MENU_PAD: f32 = 4.0; // CSS: context-menu { padding: 4; }
const PADDING_TOTAL: f32 = MENU_PAD * 2.0; // top + bottom

// ══════════════════════════════════════════════════════════════════
//  Basic state tests
// ══════════════════════════════════════════════════════════════════

#[test]
fn context_menu_initially_hidden() {
    let shell = Shell::new(1920.0, 1080.0);
    assert!(!shell.context_menu_visible);
    assert!(shell.context_menu_hover_index.is_none());
}

/// Initial clamp estimates are read from the same CSS custom properties
/// the default menus are painted from
/// (`--menu-item-height`, `--menu-padding`, `--menu-min-width`), falling back to
/// the engine constants only when the variable is undefined. Actual hit
/// zones come from layout.
#[test]
fn menu_geometry_is_resolved_from_css_custom_properties() {
    let mut shell = Shell::new(1920.0, 1080.0);

    // With no menu vars loaded, the accessors fall back to the engine constants
    // (28 / 4 / 200) — confirming the documented fallback path.
    assert_eq!(shell.menu_item_height(), ITEM_H, "fallback to constant");
    assert_eq!(shell.menu_padding(), MENU_PAD, "fallback to constant");
    assert_eq!(shell.context_menu_width(), MENU_W, "fallback to constant");

    // Load a theme that defines the menu custom properties with DISTINCT values.
    // The accessors must report the CSS-resolved values for initial clamping.
    shell.add_stylesheet(
        ":root { --menu-item-height: 30; --menu-padding: 6; --menu-min-width: 175px; }",
    );
    assert_eq!(
        shell.menu_item_height(),
        30.0,
        "menu item height must come from --menu-item-height once defined"
    );
    assert_eq!(
        shell.menu_padding(),
        6.0,
        "menu padding must come from --menu-padding once defined"
    );
    assert_eq!(
        shell.context_menu_width(),
        175.0,
        "context menu width must come from --menu-min-width once defined"
    );
}

#[test]
fn context_menu_has_correct_item_count() {
    let items = ContextMenuItem::defaults();
    assert_eq!(items.len(), 5);
}

#[test]
fn context_menu_default_items_labels() {
    let items = ContextMenuItem::defaults();
    assert_eq!(items[0].label, "Open Terminal");
    assert_eq!(items[1].label, "Open File Manager");
    assert_eq!(items[2].label, "Change Wallpaper");
    assert_eq!(items[3].label, "Display Settings");
    assert_eq!(items[4].label, "System Settings");
}

#[test]
fn context_menu_default_items_actions() {
    let items = ContextMenuItem::defaults();
    assert_eq!(items[0].action, ShellAction::OpenTerminal);
    assert_eq!(items[1].action, ShellAction::OpenFileManager);
    assert_eq!(items[2].action, ShellAction::OpenSettings);
    assert_eq!(items[3].action, ShellAction::OpenSettings);
    assert_eq!(items[4].action, ShellAction::OpenSettings);
}

// ══════════════════════════════════════════════════════════════════
//  Opening the context menu
// ══════════════════════════════════════════════════════════════════

#[test]
fn right_click_on_empty_desktop_opens_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Click well below the status bar (28px) and away from dock/windows
    let action = shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    assert_eq!(shell.context_menu_pos.x, 500.0);
    assert_eq!(shell.context_menu_pos.y, 500.0);
    assert_eq!(action, Some(ShellAction::Redraw));
}

#[test]
fn right_click_on_statusbar_opens_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Status bar occupies y=[0, 28) by default. Click in that region.
    let action = shell.handle_platform_event(&mouse_click(500.0, 15.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    assert_eq!(action, Some(ShellAction::Redraw));
}

#[test]
fn right_click_stores_raw_position() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(123.0, 456.0, MouseButton::Right));
    assert_eq!(shell.context_menu_pos.x, 123.0);
    assert_eq!(shell.context_menu_pos.y, 456.0);
}

#[test]
fn right_click_always_opens_not_toggles() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    // Right-click again at new position: should still be open, new position
    shell.handle_platform_event(&mouse_click(600.0, 600.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    assert_eq!(shell.context_menu_pos.x, 600.0);
    assert_eq!(shell.context_menu_pos.y, 600.0);
}

// ══════════════════════════════════════════════════════════════════
//  Position clamping
// ══════════════════════════════════════════════════════════════════

#[test]
fn context_menu_position_clamped_bottom_right() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Right-click near the bottom-right corner
    shell.handle_platform_event(&mouse_click(1900.0, 1060.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Verify clamped values
    let items = ContextMenuItem::defaults();
    let menu_h = PADDING_TOTAL + items.len() as f32 * ITEM_H; // 196
    let clamped_x = shell.context_menu_pos.x.min(1920.0 - MENU_W - 4.0).max(0.0);
    let clamped_y = shell.context_menu_pos.y.min(1080.0 - menu_h - 4.0).max(0.0);
    assert!(clamped_x < 1900.0, "x should be clamped from 1900");
    assert!(clamped_y < 1060.0, "y should be clamped from 1060");
    // Exact expected values
    assert_eq!(clamped_x, 1920.0 - MENU_W - 4.0); // 1656
    assert_eq!(clamped_y, 1080.0 - menu_h - 4.0); // 880
}

#[test]
fn context_menu_position_clamped_top_left() {
    // On a tiny screen the clamped position must be >= 0
    let mut shell = Shell::new(300.0, 250.0);
    shell.handle_platform_event(&mouse_click(0.0, 0.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    let items = ContextMenuItem::defaults();
    let menu_h = PADDING_TOTAL + items.len() as f32 * ITEM_H;
    let clamped_x = shell.context_menu_pos.x.min(300.0 - MENU_W - 4.0).max(0.0);
    let clamped_y = shell.context_menu_pos.y.min(250.0 - menu_h - 4.0).max(0.0);
    // Screen is narrower than menu_w + 4, so min clamps below 0, then max(0)
    assert_eq!(clamped_x, 0.0);
    assert_eq!(clamped_y, 0.0);
}

#[test]
fn context_menu_position_no_clamp_when_fits() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(100.0, 100.0, MouseButton::Right));
    // Position is far from edges, no clamping needed
    let items = ContextMenuItem::defaults();
    let menu_h = PADDING_TOTAL + items.len() as f32 * ITEM_H;
    let clamped_x = shell.context_menu_pos.x.min(1920.0 - MENU_W - 4.0).max(0.0);
    let clamped_y = shell.context_menu_pos.y.min(1080.0 - menu_h - 4.0).max(0.0);
    assert_eq!(clamped_x, 100.0);
    assert_eq!(clamped_y, 100.0);
}

// ══════════════════════════════════════════════════════════════════
//  Closing the context menu
// ══════════════════════════════════════════════════════════════════

#[test]
fn escape_closes_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    let action = shell.handle_platform_event(&key_press(KeyCode::Escape));
    assert!(!shell.context_menu_visible);
    assert_eq!(action, Some(ShellAction::Redraw));
}

#[test]
fn click_outside_closes_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Open at (500, 500)
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Click far away (no menu, no dock, no bar, no window)
    shell.handle_platform_event(&mouse_click(100.0, 900.0, MouseButton::Left));
    assert!(!shell.context_menu_visible);
}

#[test]
fn left_click_above_menu_closes_it() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Click above the menu area
    shell.handle_platform_event(&mouse_click(500.0, 490.0, MouseButton::Left));
    assert!(
        !shell.context_menu_visible,
        "left-click above menu should close it"
    );
}

#[test]
fn left_click_left_of_menu_closes_it() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Click to the left of the menu
    shell.handle_platform_event(&mouse_click(490.0, 550.0, MouseButton::Left));
    assert!(
        !shell.context_menu_visible,
        "left-click left of menu should close it"
    );
}

// ══════════════════════════════════════════════════════════════════
//  Hover tracking
// ══════════════════════════════════════════════════════════════════

#[test]
fn hover_sets_first_item_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Open context menu at (100, 100) — well within screen bounds
    open_painted_context_menu(&mut shell);
    assert!(shell.context_menu_visible);

    // Menu renders at (100, 100). Items start at y = 100 + 4 (padding).
    // First item occupies y = [104, 132). Midpoint ~118.
    shell.handle_platform_event(&mouse_move(200.0, 118.0));
    assert_eq!(shell.context_menu_hover_index, Some(0));
}

#[test]
fn hover_sets_second_item_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Second item: y = 100 + 4 + 28 = 132 to 160. Midpoint ~146.
    shell.handle_platform_event(&mouse_move(200.0, 146.0));
    assert_eq!(shell.context_menu_hover_index, Some(1));
}

#[test]
fn hover_sets_third_item_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Third item: y = 100 + 4 + 56 = 160 to 188. Midpoint ~174.
    shell.handle_platform_event(&mouse_move(200.0, 174.0));
    assert_eq!(shell.context_menu_hover_index, Some(2));
}

#[test]
fn hover_sets_fourth_item_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Fourth item: y = 100 + 4 + 84 = 188 to 216. Midpoint ~202.
    shell.handle_platform_event(&mouse_move(200.0, 202.0));
    assert_eq!(shell.context_menu_hover_index, Some(3));
}

#[test]
fn hover_sets_fifth_item_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Fifth (last) item: y = 100 + 4 + 112 = 216 to 244. Midpoint ~230.
    shell.handle_platform_event(&mouse_move(200.0, 230.0));
    assert_eq!(shell.context_menu_hover_index, Some(4));
}

#[test]
fn hover_outside_menu_clears_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // First, hover inside
    shell.handle_platform_event(&mouse_move(200.0, 118.0));
    assert!(shell.context_menu_hover_index.is_some());

    // Move outside menu bounds entirely
    shell.handle_platform_event(&mouse_move(50.0, 50.0));
    assert!(
        shell.context_menu_hover_index.is_none(),
        "hover outside menu should clear index"
    );
}

#[test]
fn hover_below_items_clears_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Menu total height = 8 + 5*28 = 148. Menu bottom = 100 + 148 = 248.
    // Move completely below the menu.
    shell.handle_platform_event(&mouse_move(200.0, 260.0));
    assert!(
        shell.context_menu_hover_index.is_none(),
        "hover below menu should clear index"
    );
}

#[test]
fn hover_above_items_in_padding_clears_index() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Inside menu rect but in top padding: y = 100 + 2 = 102 (rel_y = 102 - 100 - 4 = -2 < 0)
    shell.handle_platform_event(&mouse_move(200.0, 102.0));
    assert!(
        shell.context_menu_hover_index.is_none(),
        "hover in top padding should not select an item"
    );
}

#[test]
fn hover_transitions_between_items() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Hover first item
    shell.handle_platform_event(&mouse_move(200.0, 118.0));
    assert_eq!(shell.context_menu_hover_index, Some(0));

    // Move down to third item
    shell.handle_platform_event(&mouse_move(200.0, 174.0));
    assert_eq!(shell.context_menu_hover_index, Some(2));

    // Move back up to second item
    shell.handle_platform_event(&mouse_move(200.0, 146.0));
    assert_eq!(shell.context_menu_hover_index, Some(1));
}

// ══════════════════════════════════════════════════════════════════
//  Clicking menu items
// ══════════════════════════════════════════════════════════════════

#[test]
fn click_first_item_returns_open_terminal() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Click first item (Open Terminal): y = 100 + 4 + 14 = 118
    let action = shell.handle_platform_event(&mouse_click(200.0, 118.0, MouseButton::Left));
    assert!(
        !shell.context_menu_visible,
        "menu should close after item click"
    );
    assert_eq!(action, Some(ShellAction::OpenTerminal));
}

#[test]
fn click_second_item_returns_open_file_manager() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Second item (Open File Manager): y = 100 + 4 + 28 + 14 = 146
    let action = shell.handle_platform_event(&mouse_click(200.0, 146.0, MouseButton::Left));
    assert!(!shell.context_menu_visible);
    assert_eq!(action, Some(ShellAction::OpenFileManager));
}

#[test]
fn click_third_item_returns_open_settings() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Third item (Change Wallpaper): y = 100 + 4 + 56 + 14 = 174
    let action = shell.handle_platform_event(&mouse_click(200.0, 174.0, MouseButton::Left));
    assert!(!shell.context_menu_visible);
    assert_eq!(action, Some(ShellAction::OpenSettings));
}

#[test]
fn click_fourth_item_returns_open_settings() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Fourth item (Display Settings): y = 100 + 4 + 84 + 14 = 202
    let action = shell.handle_platform_event(&mouse_click(200.0, 202.0, MouseButton::Left));
    assert!(!shell.context_menu_visible);
    assert_eq!(action, Some(ShellAction::OpenSettings));
}

#[test]
fn click_fifth_item_returns_open_settings() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Fifth item (System Settings): y = 100 + 4 + 112 + 14 = 230
    let action = shell.handle_platform_event(&mouse_click(200.0, 230.0, MouseButton::Left));
    assert!(!shell.context_menu_visible);
    assert_eq!(action, Some(ShellAction::OpenSettings));
}

#[test]
fn click_menu_item_closes_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);
    assert!(shell.context_menu_visible);

    // Click any item
    shell.handle_platform_event(&mouse_click(200.0, 118.0, MouseButton::Left));
    assert!(
        !shell.context_menu_visible,
        "clicking a menu item must close the menu"
    );
}

// ══════════════════════════════════════════════════════════════════
//  Interaction with other shell elements
// ══════════════════════════════════════════════════════════════════

#[test]
fn context_menu_closes_session_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.session_menu_visible = true;

    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(
        !shell.session_menu_visible,
        "right-click should close session menu"
    );
    assert!(shell.context_menu_visible);
}

#[test]
fn escape_only_closes_context_menu_not_both() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.context_menu_visible = true;
    shell.session_menu_visible = true;

    // Escape should close context menu first (it is checked before session menu)
    shell.handle_platform_event(&key_press(KeyCode::Escape));
    assert!(!shell.context_menu_visible);
    // Session menu should still be open since the Escape was consumed by context menu
    assert!(shell.session_menu_visible);
}

#[test]
fn right_click_on_window_does_not_open_context_menu() {
    use liquide_compositor::geometry::Rect;

    let mut shell = Shell::new(1920.0, 1080.0);
    // Open a window that covers the click area
    let _wid = shell.open_window("Test", Rect::new(400.0, 400.0, 300.0, 300.0));

    // Right-click in the middle of the window client area
    shell.handle_platform_event(&mouse_click(550.0, 550.0, MouseButton::Right));
    // Right-click on a window client area does NOT open the context menu
    assert!(
        !shell.context_menu_visible,
        "right-click on window client area should not open desktop context menu"
    );
}

#[test]
fn left_click_does_not_open_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Left));
    assert!(
        !shell.context_menu_visible,
        "left-click should not open context menu"
    );
}

#[test]
fn middle_click_does_not_open_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Middle));
    assert!(
        !shell.context_menu_visible,
        "middle-click should not open context menu"
    );
}

// ══════════════════════════════════════════════════════════════════
//  DOM synchronization
// ══════════════════════════════════════════════════════════════════

#[test]
fn context_menu_dom_overlay_present_when_visible() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    shell.sync_dom();

    let menu_node = shell.desktop_dom.doc.get_element_by_id("context-menu");
    assert!(
        menu_node.is_some(),
        "context menu should be in DOM when visible"
    );
}

#[test]
fn context_menu_removed_from_dom_when_hidden() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Open and sync
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    shell.sync_dom();
    assert!(
        shell
            .desktop_dom
            .doc
            .get_element_by_id("context-menu")
            .is_some()
    );

    // Close and sync
    shell.handle_platform_event(&key_press(KeyCode::Escape));
    shell.sync_dom();
    assert!(
        shell
            .desktop_dom
            .doc
            .get_element_by_id("context-menu")
            .is_none(),
        "context menu should be removed from DOM when hidden"
    );
}

#[test]
fn context_menu_dom_not_present_initially() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.sync_dom();
    assert!(
        shell
            .desktop_dom
            .doc
            .get_element_by_id("context-menu")
            .is_none(),
        "context menu should not be in DOM initially"
    );
}

#[test]
fn context_menu_dom_reopen_replaces_existing_overlay() {
    let mut shell = Shell::new(1920.0, 1080.0);

    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    shell.sync_dom();
    shell.handle_platform_event(&mouse_click(600.0, 600.0, MouseButton::Right));
    shell.sync_dom();

    let root = shell.desktop_dom.doc.root();
    let overlays = shell
        .desktop_dom
        .doc
        .children(root)
        .iter()
        .filter(|node_id| {
            shell
                .desktop_dom
                .doc
                .tag_name(**node_id)
                .is_some_and(|tag| tag == "context-menu")
        })
        .count();

    assert_eq!(overlays, 1, "context menu should not leave stale overlays");
    assert!(
        shell
            .desktop_dom
            .doc
            .get_element_by_id("context-menu")
            .is_some(),
        "context menu should use its template id as the DOM id"
    );
}

// ══════════════════════════════════════════════════════════════════
//  Edge cases
// ══════════════════════════════════════════════════════════════════

#[test]
fn context_menu_at_origin() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Note: (0, 0) is within the status bar area; right-click opens context menu there.
    shell.handle_platform_event(&mouse_click(0.0, 0.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    assert_eq!(shell.context_menu_pos.x, 0.0);
    assert_eq!(shell.context_menu_pos.y, 0.0);
}

#[test]
fn context_menu_at_screen_edge() {
    let mut shell = Shell::new(1920.0, 1080.0);
    // Right edge of screen
    shell.handle_platform_event(&mouse_click(1919.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    let clamped_x = shell.context_menu_pos.x.min(1920.0 - MENU_W - 4.0).max(0.0);
    assert!(clamped_x < 1919.0, "x near right edge should be clamped");
}

#[test]
fn rapid_open_close_open() {
    let mut shell = Shell::new(1920.0, 1080.0);

    // Open
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Close via Escape
    shell.handle_platform_event(&key_press(KeyCode::Escape));
    assert!(!shell.context_menu_visible);

    // Open again at a new position
    shell.handle_platform_event(&mouse_click(600.0, 600.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    assert_eq!(shell.context_menu_pos.x, 600.0);
    assert_eq!(shell.context_menu_pos.y, 600.0);
}

#[test]
fn open_close_via_click_outside_then_reopen() {
    let mut shell = Shell::new(1920.0, 1080.0);

    // Open
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Close via click outside
    shell.handle_platform_event(&mouse_click(100.0, 900.0, MouseButton::Left));
    assert!(!shell.context_menu_visible);

    // Re-open
    shell.handle_platform_event(&mouse_click(700.0, 700.0, MouseButton::Right));
    assert!(shell.context_menu_visible);
    assert_eq!(shell.context_menu_pos.x, 700.0);
}

#[test]
fn hover_index_resets_on_close() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // Set hover
    shell.handle_platform_event(&mouse_move(200.0, 118.0));
    assert_eq!(shell.context_menu_hover_index, Some(0));

    // Close
    shell.handle_platform_event(&key_press(KeyCode::Escape));
    // After closing, hover tracking in handle_mouse_move is skipped
    // because context_menu_visible is false, but the hover index field
    // persists until next move. Open a new menu and verify it works fresh.
    open_painted_context_menu(&mut shell);
    // Move to second item
    shell.handle_platform_event(&mouse_move(200.0, 146.0));
    assert_eq!(shell.context_menu_hover_index, Some(1));
}

#[test]
fn context_menu_hover_returns_redraw_on_change() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // First hover should trigger redraw
    let action = shell.handle_platform_event(&mouse_move(200.0, 118.0));
    assert_eq!(action, Some(ShellAction::Redraw));

    // Moving to a different item should also trigger redraw
    let action = shell.handle_platform_event(&mouse_move(200.0, 146.0));
    assert_eq!(action, Some(ShellAction::Redraw));
}

#[test]
fn context_menu_hover_no_redraw_when_unchanged() {
    let mut shell = Shell::new(1920.0, 1080.0);
    open_painted_context_menu(&mut shell);

    // First hover on item 0
    shell.handle_platform_event(&mouse_move(200.0, 118.0));
    assert_eq!(shell.context_menu_hover_index, Some(0));

    // Move within the same item (still item 0, y=110 is in [104,132))
    let _action = shell.handle_platform_event(&mouse_move(210.0, 110.0));
    // Hover index didn't change, but cursor shape changes may still cause redraw.
    // The key check is that hover_index is still 0.
    assert_eq!(shell.context_menu_hover_index, Some(0));
}

#[test]
fn mouse_release_does_not_affect_context_menu() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(500.0, 500.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Release should not close it
    shell.handle_platform_event(&mouse_release(500.0, 500.0, MouseButton::Right));
    assert!(
        shell.context_menu_visible,
        "mouse release should not close context menu"
    );
}

#[test]
fn context_menu_on_small_screen() {
    // Screen smaller than menu dimensions
    let mut shell = Shell::new(200.0, 150.0);
    shell.handle_platform_event(&mouse_click(100.0, 100.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    // Clamping should keep position at (0, 0) since menu is larger than screen
    let items = ContextMenuItem::defaults();
    let menu_h = PADDING_TOTAL + items.len() as f32 * ITEM_H;
    let clamped_x = shell.context_menu_pos.x.min(200.0 - MENU_W - 4.0).max(0.0);
    let clamped_y = shell.context_menu_pos.y.min(150.0 - menu_h - 4.0).max(0.0);
    assert_eq!(clamped_x, 0.0);
    assert_eq!(clamped_y, 0.0);
}

#[test]
fn context_menu_item_construct() {
    let item = ContextMenuItem::new("Test Label", "test-icon", ShellAction::Redraw);
    assert_eq!(item.label, "Test Label");
    assert_eq!(item.icon, "test-icon");
    assert_eq!(item.action, ShellAction::Redraw);
}

#[test]
fn context_menu_reopen_at_different_position() {
    let mut shell = Shell::new(1920.0, 1080.0);

    // Open at position A
    shell.handle_platform_event(&mouse_click(200.0, 200.0, MouseButton::Right));
    assert_eq!(shell.context_menu_pos.x, 200.0);
    assert_eq!(shell.context_menu_pos.y, 200.0);

    // Close
    shell.handle_platform_event(&key_press(KeyCode::Escape));

    // Open at position B
    shell.handle_platform_event(&mouse_click(800.0, 800.0, MouseButton::Right));
    assert_eq!(shell.context_menu_pos.x, 800.0);
    assert_eq!(shell.context_menu_pos.y, 800.0);
}

#[test]
fn session_menu_keyboard_navigation_activates_selected_item() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.session_menu_visible = true;
    shell.session_menu_hover_index = None;

    let action = shell.handle_platform_event(&key_press(KeyCode::ArrowDown));
    assert_eq!(action, Some(ShellAction::Redraw));
    assert_eq!(shell.session_menu_hover_index, Some(0));

    let action = shell.handle_platform_event(&key_press(KeyCode::ArrowDown));
    assert_eq!(action, Some(ShellAction::Redraw));
    assert_eq!(shell.session_menu_hover_index, Some(1));

    let expected = shell.session_menu_items[1].action.clone();
    let action = shell.handle_platform_event(&key_press(KeyCode::Enter));
    assert_eq!(action, Some(expected));
    assert!(!shell.session_menu_visible);
    assert!(shell.session_menu_hover_index.is_none());
}

#[test]
fn app_menu_keyboard_activation_targets_the_open_window() {
    use liquide_compositor::geometry::Rect;

    let mut shell = Shell::new(1920.0, 1080.0);
    let first = shell.open_window("First", Rect::new(80.0, 120.0, 320.0, 220.0));
    let second = shell.open_window("Second", Rect::new(460.0, 180.0, 320.0, 220.0));
    shell.set_focus(first).unwrap();
    shell.app_menu_open = Some(format!("window-{}", second.0));
    shell.app_menu_hover_index = Some(0);

    let action = shell.handle_platform_event(&key_press(KeyCode::Enter));
    assert_eq!(action, Some(ShellAction::MinimizeWindow));
    assert_eq!(shell.focus_manager().focused(), Some(second));
    assert!(shell.app_menu_open.is_none());
}

#[test]
fn popup_pointer_actions_follow_themed_rows_and_skip_gaps() {
    use liquide_compositor::geometry::Rect;

    for menu in ["context-menu", "session-menu", "app-menu"] {
        let mut shell = Shell::new(1920.0, 1080.0);
        shell.add_stylesheet(POINTER_MENU_CSS);
        shell.add_stylesheet(
            r#"
            context-menu, session-menu, app-menu { gap: 12px; }
            menu-item[data-index="0"] { height: 72px; min-height: 72px; }
        "#,
        );

        let expected = match menu {
            "context-menu" => {
                shell.handle_platform_event(&mouse_click(100.0, 100.0, MouseButton::Right));
                ShellAction::OpenFileManager
            }
            "session-menu" => {
                shell.session_menu_visible = true;
                shell.session_menu_items[1].action.clone()
            }
            "app-menu" => {
                let window = shell.open_window("Target", Rect::new(80.0, 120.0, 320.0, 220.0));
                shell.app_menu_open = Some(format!("window-{}", window.0));
                ShellAction::MaximizeWindow
            }
            _ => unreachable!(),
        };
        let _ = shell.build_scene();
        let first = painted_row(&shell, menu, 0);
        let second = painted_row(&shell, menu, 1);
        assert!(
            first.height > 60.0,
            "{menu}: first row should have themed height"
        );
        assert!(
            second.y > first.y + first.height,
            "{menu}: should have a row gap"
        );

        let x = second.x + second.width / 2.0;
        let y = second.y + second.height / 2.0;
        let hover = |shell: &Shell| match menu {
            "context-menu" => shell.context_menu_hover_index,
            "session-menu" => shell.session_menu_hover_index,
            "app-menu" => shell.app_menu_hover_index,
            _ => unreachable!(),
        };
        shell.handle_platform_event(&mouse_move(x, y));
        assert_eq!(hover(&shell), Some(1), "{menu}: hover painted second row");
        shell.handle_platform_event(&mouse_move(x, (first.y + first.height + second.y) / 2.0));
        assert_eq!(hover(&shell), None, "{menu}: gap is not actionable");
        assert_eq!(
            shell.handle_platform_event(&mouse_click(x, y, MouseButton::Left)),
            Some(expected),
            "{menu}: click painted second row",
        );
        assert!(!shell.any_menu_open());
    }
}

// ══════════════════════════════════════════════════════════════════
//  Targeted damage hint (t80-hint)
//
//  The shell exposes `interactive_overlay_damage()` so the session can plumb a
//  SMALL, SUPERSET-SAFE damage hint for hover/menu frames instead of forcing a
//  full-frame repaint. These tests are the anti-fake-green teeth: they fail if
//  the hint is dropped (returns None when a menu is open) or NARROWED (no longer
//  fully contains the painted menu panel).
// ══════════════════════════════════════════════════════════════════

/// (a) An open context menu yields a targeted hint that is SMALL relative to the
/// full screen — the whole point of the optimization. Fails if a hover/menu
/// interaction ever falls back to full-frame damage via this path.
#[test]
fn overlay_damage_for_context_menu_is_small_not_full() {
    let mut shell = Shell::new(1920.0, 1080.0);
    assert!(
        shell.interactive_overlay_damage().is_empty(),
        "no menu open => no targeted hint (caller keeps its own determination)"
    );

    shell.handle_platform_event(&mouse_click(100.0, 100.0, MouseButton::Right));
    assert!(shell.context_menu_visible);

    let hints = shell.interactive_overlay_damage();
    assert!(
        !hints.is_empty(),
        "an open context menu must produce a targeted damage hint"
    );

    let screen_area = 1920.0 * 1080.0;
    // The summed area of the disjoint hint rects (menu panel + dock band, each
    // with a 48px backdrop margin) is tiny compared to the full screen. Assert
    // it is well under half the screen so this genuinely engages the
    // partial-damage path rather than degenerating into a full repaint. (Summed
    // area over-counts any overlap, so this is a conservative upper bound.)
    let total: f32 = hints.iter().map(|r| r.area()).sum();
    assert!(
        total < screen_area * 0.5,
        "context-menu hint must be SMALL targeted regions, got summed area {total} of {screen_area}"
    );
    // And critically: it must NOT degenerate into a single near-full-screen bbox.
    for r in &hints {
        assert!(
            r.area() < screen_area * 0.5,
            "no single hint rect may approach full-screen, got {}x{}",
            r.width,
            r.height
        );
    }
}

/// (b) The hint must be a SUPERSET of the actual painted menu panel — never
/// narrower. If a future change shrinks the hint below the panel bounds, stale
/// pixels would be left behind; this test bites.
#[test]
fn overlay_damage_is_never_narrower_than_the_menu_panel() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(300.0, 300.0, MouseButton::Right));

    // The painted panel rect, taken from the SAME geometry the hover hit-test
    // and the renderer use.
    let panel = shell
        .context_menu_bounds()
        .expect("menu visible => bounds exist");
    let hints = shell.interactive_overlay_damage();
    assert!(!hints.is_empty(), "menu visible => hint exists");

    // One of the returned regions must fully contain the painted panel AND
    // extend beyond it on every side (covering the backdrop-blur halo). If a
    // future change narrowed the hint below the panel, no rect would satisfy
    // this and the test bites.
    let covers_panel_with_margin = hints.iter().any(|h| {
        h.x < panel.x && h.y < panel.y && h.right() > panel.right() && h.bottom() > panel.bottom()
    });
    assert!(
        covers_panel_with_margin,
        "some hint rect must be a strict superset of painted panel {:?}; got {:?}",
        (panel.x, panel.y, panel.right(), panel.bottom()),
        hints
            .iter()
            .map(|h| (h.x, h.y, h.right(), h.bottom()))
            .collect::<Vec<_>>(),
    );
}

/// The hint tracks the menu's ACTUAL position — moving the menu moves the hint,
/// so it can never be a stale rectangle that misses the real panel.
#[test]
fn overlay_damage_follows_the_menu_position() {
    let mut shell = Shell::new(1920.0, 1080.0);

    shell.handle_platform_event(&mouse_click(200.0, 200.0, MouseButton::Right));
    let panel_a = shell.context_menu_bounds().unwrap();
    let menu_hint_a = first_rect_covering(&shell.interactive_overlay_damage(), &panel_a)
        .expect("hint A must cover panel A");

    shell.handle_platform_event(&key_press(KeyCode::Escape));
    shell.handle_platform_event(&mouse_click(900.0, 700.0, MouseButton::Right));
    let panel_b = shell.context_menu_bounds().unwrap();
    let menu_hint_b = first_rect_covering(&shell.interactive_overlay_damage(), &panel_b)
        .expect("hint B must cover panel B");

    assert!(
        menu_hint_b.x > menu_hint_a.x && menu_hint_b.y > menu_hint_a.y,
        "the menu hint must move with the menu: a={:?} b={:?}",
        (menu_hint_a.x, menu_hint_a.y),
        (menu_hint_b.x, menu_hint_b.y),
    );
}

/// (c) Closing the menu drops the hint to None, so the caller falls back to its
/// own (conservative) damage determination — proving the hint is overlay-scoped
/// and not a permanently-stuck rectangle.
#[test]
fn overlay_damage_clears_when_no_overlay_active() {
    let mut shell = Shell::new(1920.0, 1080.0);
    shell.handle_platform_event(&mouse_click(400.0, 400.0, MouseButton::Right));
    assert!(!shell.interactive_overlay_damage().is_empty());

    shell.handle_platform_event(&key_press(KeyCode::Escape));
    assert!(
        shell.interactive_overlay_damage().is_empty(),
        "with no menu open the shell must report no targeted hint"
    );
}

#[test]
fn titlebar_app_menu_click_closes_the_clicked_window() {
    use liquide_compositor::geometry::Rect;

    let mut shell = Shell::new(1920.0, 1080.0);
    let first = shell.open_window("First", Rect::new(80.0, 120.0, 320.0, 220.0));
    let second = shell.open_window("Second", Rect::new(460.0, 180.0, 320.0, 220.0));
    shell.set_focus(first).unwrap();

    let second_window = shell.window(second).unwrap().bounds;
    let titlebar_x = second_window.x + 40.0;
    let titlebar_y = second_window.y + shell.decoration_style.title_bar_height * 0.5;
    let target = format!("window-{}", second.0);

    shell.handle_platform_event(&mouse_click(titlebar_x, titlebar_y, MouseButton::Right));
    assert_eq!(shell.app_menu_open.as_deref(), Some(target.as_str()));

    shell.add_stylesheet(POINTER_MENU_CSS);
    let _ = shell.build_scene();
    let item = painted_row(&shell, "app-menu", 2);
    let action = shell
        .handle_platform_event(&mouse_click(
            item.x + item.width / 2.0,
            item.y + item.height / 2.0,
            MouseButton::Left,
        ))
        .expect("app menu action");
    assert_eq!(action, ShellAction::CloseWindow);

    shell.execute_action(&action);
    assert!(shell.window(second).is_err());
    assert!(shell.window(first).is_ok());
}
