use std::io::{BufRead, BufReader};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::mpsc,
    thread,
};

use serde::Deserialize;
use std::{sync::mpsc::Sender, time::Duration};

use super::Event;

use crate::{
    CursorPos, MOUSE_REFRESH_DELAY_MS, Monitor, PIXEL_THRESHOLD, PIXEL_THRESHOLD_SECONDARY, Side,
    WaybarInstance,
};

#[derive(Deserialize)]
pub struct Client {
    workspace: Workspace,
    // 0 = normal, 2 = fullscreen
    fullscreen: u8,
}

#[derive(Deserialize)]
pub struct Workspace {
    id: Option<i32>,
    address: Option<String>,
}

/// Helper to communicate with Hyprland Socket instead of spawning processes
pub fn hypr_query(cmd: &str) -> Option<String> {
    let socket_path = format!(
        "{}/hypr/{}/.socket.sock",
        std::env::var("XDG_RUNTIME_DIR").ok()?,
        std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?
    );
    let mut stream = UnixStream::connect(socket_path).ok()?;
    stream.write_all(cmd.as_bytes()).ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    Some(response)
}

pub fn get_cursor_pos() -> Option<CursorPos> {
    serde_json::from_str(&hypr_query("j/cursorpos")?).ok()
}

/// All connected monitors, each with its position in the global layout
pub fn get_monitors() -> Option<Vec<Monitor>> {
    serde_json::from_str(&hypr_query("j/monitors")?).ok()
}

/// All open windows across every monitor and workspace
pub fn get_clients() -> Option<Vec<Client>> {
    serde_json::from_str(&hypr_query("j/clients")?).ok()
}

/// Returns (has_windows, has_fullscreen) for the given workspace
pub fn workspace_state(workspace: &Workspace, clients: &[Client]) -> (bool, bool) {
    let mut on_ws = clients
        .iter()
        .filter(|c| {
            c.workspace.address.as_ref().is_some_and(|add| Some(add) == workspace.address.as_ref()) ||
            c.workspace.id.as_ref().is_some_and(|id| Some(id) == workspace.id.as_ref())
        })
        .peekable();

    let has_windows = on_ws.peek().is_some();
    let has_fullscreen = on_ws.any(|c| c.fullscreen == 2);

    (has_windows, has_fullscreen)
}

/// Sends a notification through Hyprland's built-in notification system.
/// `icon`: 0 warning, 1 info, 2 hint, 3 error, 5 ok, -1 none. `color` 0 = icon default.
pub fn notify(icon: i32, time_ms: u64, message: &str) {
    // The command is newline-terminated on the wire, so the message must stay one line.
    let message = message.replace('\n', " ");
    let _ = hypr_query(&format!("notify {icon} {time_ms} 0 {message}"));
}

/// Watches the compositor event stream and send updates to the main thread
pub fn hyprland_events_listener(tx: mpsc::Sender<Event>) {
    thread::spawn(move || {
        let Some(reader) = connect_hypr_socket() else {
            panic!("could not connect to hyprland socket")
        };

        for line in reader.lines().map_while(Result::ok) {
            // Clients related updates (windows opened, closed or moved)
            if line.contains("openwindow")
                || line.contains("closewindow")
                || line.contains("movewindow")
                || line.contains("fullscreen")
            {
                let Some(clients) = get_clients() else {
                    continue;
                };

                tx.send(Event::WindowsUpdate(clients)).ok();
            }

            // Monitor related updates (workspace change, monitor plugged in etc)
            if line.contains("monitor") || line.contains("workspace") {
                let Some(monitors) = get_monitors() else {
                    continue;
                };

                tx.send(Event::MonitorUpdates(monitors)).ok();
            }
        }
    });
}

fn connect_hypr_socket() -> Option<BufReader<UnixStream>> {
    let socket_path = format!(
        "{}/hypr/{}/.socket2.sock",
        std::env::var("XDG_RUNTIME_DIR").unwrap(),
        std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap()
    );
    let stream = UnixStream::connect(&socket_path).ok()?;
    let reader = BufReader::new(stream);

    Some(reader)
}

/// Sends the mouse position to the main thread at a constant polling rate
pub fn spawn_mouse_position_updater(tx: Sender<Event>) {
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_millis(MOUSE_REFRESH_DELAY_MS));

            let Some(pos) = get_cursor_pos() else {
                continue;
            };

            tx.send(Event::CursorUpdate(pos)).ok();
        }
    });
}

/// Returns true if the cursor is within the instance's workspace
/// and if it's close enough to the side.
pub fn resolve_cursor_edge(
    pos: &CursorPos,
    active_monitor: &Monitor,
    instance: &WaybarInstance,
) -> bool {
    match instance.process.covers_monitor(&active_monitor.name) {
        false => false,
        true => {
            let side = instance.process.side;
            let threshold = match instance.cursor_edge {
                true => PIXEL_THRESHOLD_SECONDARY,
                false => PIXEL_THRESHOLD,
            };
            distance_from_edge(pos, active_monitor, side) <= threshold
        }
    }
}

/// Returns the distance in pixels from the cursor to the desired edge.
fn distance_from_edge(pos: &CursorPos, active_monitor: &Monitor, side: Side) -> i32 {
    // Scaling fix: Mouse position in impl Monitor
    match side {
        Side::Top => pos.y - active_monitor.y,
        Side::Bottom => (active_monitor.y + active_monitor.logical_height()) - pos.y,
        Side::Left => pos.x - active_monitor.x,
        Side::Right => (active_monitor.x + active_monitor.logical_width()) - pos.x,
    }
}
