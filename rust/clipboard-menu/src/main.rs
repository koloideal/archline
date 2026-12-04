//! Clipboard history picker: cliphist backend, GTK4 UI, paste into the previous window.
//! Rust rewrite of clipboard-menu.py — fast cold start.

use gtk4::prelude::*;
use gtk4::{gdk, gio, glib, pango};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

const APP_ID: &str = "dev.clipboard.menu";
const MAX_ITEMS: usize = 120;
const TERMINAL_CLASSES: [&str; 10] = [
    "kitty", "alacritty", "foot", "wezterm", "ghostty", "konsole",
    "gnome-terminal", "xterm", "st", "footclient",
];

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(".cache")
        });
    base.join("clipboard-menu")
}

fn notify(summary: &str, body: &str) {
    let _ = Command::new("notify-send")
        .arg(summary)
        .arg(body)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn have_cliphist() -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|p| p.join("cliphist").is_file()))
        .unwrap_or(false)
}

fn daemon_running() -> bool {
    let Ok(proc_dir) = std::fs::read_dir("/proc") else { return false };
    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() {
            continue;
        }
        let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else { continue };
        if raw.is_empty() {
            continue;
        }
        let args: Vec<&[u8]> = raw.split(|&b| b == 0).filter(|a| !a.is_empty()).collect();
        let is_wl_paste = args
            .first()
            .and_then(|a| a.split(|&b| b == b'/').last())
            .map(|a| a == b"wl-paste")
            .unwrap_or(false);
        if !is_wl_paste {
            continue;
        }
        let has = |needle: &[u8]| args.iter().any(|a| *a == needle);
        if has(b"--watch") && has(b"cliphist") && has(b"store") {
            return true;
        }
    }
    false
}

fn ensure_daemon() -> bool {
    if !have_cliphist() {
        notify("Буфер обмена", "cliphist не найден");
        return false;
    }
    if !daemon_running() {
        let _ = Command::new("wl-paste")
            .args(["--watch", "cliphist", "store"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    true
}

struct ClipItem {
    raw: String,
    id: String,
    is_binary: bool,
    image_ext: Option<String>,
    title: String,
    subtitle: String,
    search: String,
}

fn is_dim_token(tok: &str) -> bool {
    let mut parts = tok.split('x');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), None) => {
            !a.is_empty() && !b.is_empty()
                && a.bytes().all(|c| c.is_ascii_digit())
                && b.bytes().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

/// Parse `[[ binary data <size> <ext> [<dim>x<dim>] ]]` previews.
fn parse_item(raw: String) -> Option<Rc<ClipItem>> {
    let (id, preview) = raw.split_once('\t')?;
    if id.is_empty() {
        return None;
    }
    let id = id.to_string();
    let preview = if preview.is_empty() { " ".to_string() } else { preview.to_string() };
    let preview = preview.as_str();
    let mut is_binary = false;
    let mut image_ext = None;
    let mut title = preview.to_string();
    let mut subtitle = "текст".to_string();
    let mut search = preview.to_lowercase();

    if preview.starts_with("[[ binary data") || preview.starts_with("[[binary data") {
        if let Some(inner) = preview
            .trim()
            .strip_prefix("[[")
            .and_then(|s| s.strip_suffix("]]"))
        {
            let tokens: Vec<&str> = inner.split_whitespace().collect();
            let rest: Vec<&str> = tokens
                .iter()
                .skip_while(|t| **t == "binary" || **t == "data")
                .cloned()
                .collect();
            if !rest.is_empty() {
                is_binary = true;
                let mut parts: Vec<&str> = rest;
                let mut dim = "";
                if let Some(last) = parts.last() {
                    if is_dim_token(last) {
                        dim = last;
                        parts.pop();
                    }
                }
                let mut ext = "bin".to_string();
                if let Some(e) = parts.last() {
                    let candidate = e.to_lowercase();
                    let valid = !candidate.is_empty()
                        && candidate.len() <= 16
                        && candidate.bytes().enumerate().all(|(i, c)| {
                            c.is_ascii_alphanumeric()
                                || (i > 0 && (c == b'+' || c == b'.' || c == b'-'))
                        });
                    if valid {
                        ext = candidate;
                        parts.pop();
                    }
                }
                let size = parts.join(" ");
                title = format!("Изображение · {}", ext);
                let bits: Vec<&str> = [dim, size.as_str()]
                    .into_iter()
                    .filter(|b| !b.is_empty())
                    .collect();
                subtitle = if bits.is_empty() {
                    "бинарные данные".to_string()
                } else {
                    bits.join(" · ")
                };
                search = format!("изображение image {} {}", ext, dim).to_lowercase();
                if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp") {
                    image_ext = Some(ext);
                }
            }
        }
    }

    Some(Rc::new(ClipItem {
        raw,
        id,
        is_binary,
        image_ext,
        title,
        subtitle,
        search,
    }))
}

fn load_items() -> Vec<Rc<ClipItem>> {
    let Ok(out) = Command::new("cliphist")
        .arg("list")
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .take(MAX_ITEMS)
        .filter_map(|l| parse_item(l.to_string()))
        .collect()
}

fn decode_item(id: &str) -> Option<Vec<u8>> {
    let out = Command::new("cliphist")
        .args(["decode", id])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if out.status.success() {
        Some(out.stdout)
    } else {
        None
    }
}

/// Decode + cache the original image file, return its path.
fn image_path(id: &str, ext: &str) -> Option<PathBuf> {
    if !id.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let cache = cache_dir();
    std::fs::create_dir_all(&cache).ok()?;
    let path = cache.join(format!("{}.{}", id, ext));
    if path.is_file() && std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false) {
        return Some(path);
    }
    let data = decode_item(id)?;
    let tmp = cache.join(format!(".{}.{}.tmp", id, std::process::id()));
    std::fs::write(&tmp, &data).ok()?;
    std::fs::rename(&tmp, &path).ok()?;
    Some(path)
}

fn active_window() -> serde_json::Value {
    let Ok(out) = Command::new("hyprctl")
        .args(["activewindow", "-j"])
        .stderr(Stdio::null())
        .output()
    else {
        return serde_json::Value::Null;
    };
    if !out.status.success() {
        return serde_json::Value::Null;
    }
    serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null)
}

/// Return the pid of an already-open picker window, if Hyprland has one.
fn existing_window_pid() -> Option<i64> {
    let out = Command::new("hyprctl")
        .args(["clients", "-j"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let clients: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let this_pid = std::process::id() as i64;
    clients.as_array()?.iter().find_map(|client| {
        let class = client.get("class").and_then(|v| v.as_str()).unwrap_or("");
        let initial_class = client
            .get("initialClass")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if class != APP_ID && initial_class != APP_ID {
            return None;
        }
        client
            .get("pid")
            .and_then(|v| v.as_i64())
            .filter(|pid| *pid > 0 && *pid != this_pid)
    })
}

/// Super+C acts as a toggle: a second invocation closes the open picker.
/// The picker is ephemeral, so terminating its process is equivalent to Escape:
/// no clipboard state lives in the UI process itself.
fn close_existing_window() -> bool {
    let Some(pid) = existing_window_pid() else { return false };
    Command::new("kill")
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn lua_escape(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"")
}

fn send_shortcut(mods: &str, key: &str, address: &str) -> bool {
    let mut fields = format!("mods = \"{}\", key = \"{}\"", lua_escape(mods), lua_escape(key));
    let addr_ok = !address.is_empty()
        && address.starts_with("0x")
        && address[2..].bytes().all(|c| c.is_ascii_hexdigit());
    if addr_ok {
        fields += &format!(", window = \"address:{}\"", lua_escape(address));
    }
    let lua = format!("hl.dsp.send_shortcut({{ {} }})", fields);
    Command::new("hyprctl")
        .args(["dispatch", &lua])
        .stderr(Stdio::null())
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "ok")
        .unwrap_or(false)
}

fn paste_into(target: &serde_json::Value) {
    let cls = target
        .get("class")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_lowercase();
    let address = target
        .get("address")
        .and_then(|c| c.as_str())
        .unwrap_or("");
    let terminal = TERMINAL_CLASSES.iter().any(|t| cls.contains(t));
    if terminal && (send_shortcut("CONTROL SHIFT", "v", address) || send_shortcut("CONTROL SHIFT", "v", "")) {
        return;
    }
    if send_shortcut("CONTROL", "v", address) || send_shortcut("CONTROL", "v", "") {
        return;
    }
    let _ = send_shortcut("SHIFT", "Insert", address) || send_shortcut("SHIFT", "Insert", "");
}

fn plural_items(count: usize) -> &'static str {
    if count % 10 == 1 && count % 100 != 11 {
        "элемент"
    } else if matches!(count % 10, 2 | 3 | 4) && !matches!(count % 100, 12 | 13 | 14) {
        "элемента"
    } else {
        "элементов"
    }
}

fn copy_item(item: &ClipItem) -> bool {
    let Some(data) = decode_item(&item.id) else {
        notify("Буфер обмена", "Не удалось прочитать элемент истории");
        return false;
    };
    let Ok(mut child) = Command::new("wl-copy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&data);
    }
    match child.wait() {
        Ok(s) if s.success() => true,
        _ => {
            notify("Буфер обмена", "Не удалось скопировать элемент");
            false
        }
    }
}

const CSS: &str = r#"
window.background, .clipboard-window {
    background: #1d2021;
    color: #ebdbb2;
    opacity: 1;
}
.clipboard-root {
    background: #1d2021;
    opacity: 1;
    padding: 14px;
}
.clipboard-search {
    min-height: 42px;
    margin-bottom: 10px;
    padding: 0 14px;
    border: 1px solid rgba(254, 128, 25, 0.55);
    border-radius: 14px;
    background-color: #282828;
    color: #ebdbb2;
    caret-color: #fe8019;
    font-family: "Onest", "JetBrainsMono Nerd Font", sans-serif;
    font-size: 15px;
}
.clipboard-search:focus {
    border-color: #fe8019;
    box-shadow: 0 0 0 1px rgba(254, 128, 25, 0.28);
}
.clipboard-list {
    background-color: transparent;
}
.clipboard-row {
    margin: 2px 0;
    padding: 0;
    border: 1px solid transparent;
    border-radius: 13px;
    background-color: rgba(40, 40, 40, 0.72);
}
.clipboard-row:hover {
    background-color: rgba(60, 56, 54, 0.88);
}
.clipboard-row:selected {
    border-color: #fe8019;
    background-color: rgba(254, 128, 25, 0.17);
}
.clip-item {
    padding: 9px 11px;
}
.clip-icon {
    min-width: 34px;
    color: #fe8019;
    font-family: "JetBrainsMono Nerd Font", sans-serif;
    font-size: 19px;
}
.clip-image {
    min-width: 84px;
    min-height: 52px;
    margin-right: 8px;
    border-radius: 8px;
    background-color: #32302f;
}
.clip-title {
    color: #ebdbb2;
    font-family: "Onest", "JetBrainsMono Nerd Font", sans-serif;
    font-size: 13px;
}
.clip-subtitle {
    color: #a89984;
    font-family: "Onest", sans-serif;
    font-size: 10px;
}
.clip-footer {
    margin-top: 10px;
}
.clip-count {
    color: #a89984;
    font-family: "Onest", sans-serif;
    font-size: 11px;
}
.clip-clear {
    padding: 7px 12px;
    border: 1px solid rgba(251, 73, 52, 0.38);
    border-radius: 11px;
    background-color: rgba(251, 73, 52, 0.10);
    color: #fb4934;
    font-family: "Onest", sans-serif;
    font-size: 11px;
}
.clip-clear:hover {
    background-color: rgba(251, 73, 52, 0.22);
}
.clip-clear.confirm {
    border-color: #fb4934;
    background-color: #fb4934;
    color: #1d2021;
    font-weight: 700;
}
scrollbar slider {
    min-width: 6px;
    border-radius: 4px;
    background-color: rgba(254, 128, 25, 0.45);
}
"#;

struct State {
    rows: Vec<(gtk4::ListBoxRow, Option<Rc<ClipItem>>)>,
    items: Vec<Rc<ClipItem>>,
    done: bool,
    clear_armed: bool,
    target: serde_json::Value,
    image_tx: std_mpsc::Sender<(String, String)>,
    pictures: HashMap<String, gtk4::Picture>,
}

type Shared<T> = Rc<T>;

fn main() {
    let boot = std::time::Instant::now();
    let timing = std::env::var_os("CLIPBOARD_MENU_TIMING").is_some();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|a| a == "--daemon" || a == "daemon").unwrap_or(false) {
        std::process::exit(if ensure_daemon() { 0 } else { 1 });
    }
    if !ensure_daemon() {
        std::process::exit(1);
    }
    if close_existing_window() {
        std::process::exit(0);
    }

    // cairo renderer: vulkan/gl init on NVIDIA costs ~150 ms on first frame
    if std::env::var_os("GSK_RENDERER").is_none() {
        unsafe { std::env::set_var("GSK_RENDERER", "cairo") };
    }

    if timing { eprintln!("t+{:>4?} pre-gtk (daemon+activewindow)", boot.elapsed()); }
    let target = active_window();
    glib::set_prgname(Some(APP_ID));
    gtk4::init().expect("gtk4 init failed");
    if timing { eprintln!("t+{:>4?} gtk init", boot.elapsed()); }
    let main_loop = glib::MainLoop::new(None, false);
    build_ui(&main_loop, target, boot, timing);
    if timing { eprintln!("t+{:>4?} entering main loop", boot.elapsed()); }
    main_loop.run();
}

fn build_ui(main_loop: &glib::MainLoop, target: serde_json::Value, boot: std::time::Instant, timing: bool) {
    let timing_enabled = timing;
    let Some(display) = gdk::Display::default() else {
        notify("Буфер обмена", "Не найден Wayland/GTK display");
        return;
    };
    let prov = gtk4::CssProvider::new();
    prov.load_from_data(CSS);
    gtk4::style_context_add_provider_for_display(
        &display,
        &prov,
        gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    // image decode worker: (id, ext) jobs in on std channel, (id, path) out on async channel
    let (job_tx, job_rx) = std_mpsc::channel::<(String, String)>();
    let (result_tx, result_rx) = async_channel::unbounded::<(String, PathBuf)>();
    std::thread::spawn(move || {
        while let Ok((id, ext)) = job_rx.recv() {
            if let Some(path) = image_path(&id, &ext) {
                let _ = result_tx.send_blocking((id, path));
            }
        }
    });

    let state = Rc::new(RefCell::new(State {
        rows: Vec::new(),
        items: Vec::new(),
        done: false,
        clear_armed: false,
        target,
        image_tx: job_tx,
        pictures: HashMap::new(),
    }));

    // ---- widgets -------------------------------------------------------------
    let search = gtk4::Entry::builder()
        .placeholder_text("Поиск в истории…")
        .build();
    search.add_css_class("clipboard-search");

    let listbox = gtk4::ListBox::new();
    listbox.add_css_class("clipboard-list");
    listbox.set_selection_mode(gtk4::SelectionMode::Single);

    let scroll = gtk4::ScrolledWindow::builder()
        .vexpand(true)
        .child(&listbox)
        .build();
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);

    let count = gtk4::Label::new(None);
    count.add_css_class("clip-count");
    count.set_hexpand(true);
    count.set_xalign(0.0);
    let clear_button = gtk4::Button::with_label("Очистить историю");
    clear_button.add_css_class("clip-clear");
    let footer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    footer.add_css_class("clip-footer");
    footer.append(&count);
    footer.append(&clear_button);

    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root.add_css_class("clipboard-root");
    root.append(&search);
    root.append(&scroll);
    root.append(&footer);

    let win = gtk4::Window::builder()
        .title("Буфер обмена")
        .child(&root)
        .default_width(680)
        .default_height(540)
        .resizable(false)
        .decorated(false)
        .build();
    win.add_css_class("clipboard-window");

    // ---- shared helpers --------------------------------------------------------
    fn query_of(search: &gtk4::Entry) -> String {
        search.text().to_lowercase()
    }
    fn item_matches(item: &ClipItem, query: &str) -> bool {
        query.is_empty() || item.search.contains(query)
    }
    fn vis_rows(st: &State, query: &str) -> Vec<gtk4::ListBoxRow> {
        st.rows
            .iter()
            .filter(|(_, item)| item.as_ref().map(|i| item_matches(i, query)).unwrap_or(true))
            .map(|(r, _)| r.clone())
            .collect()
    }

    let apply_filter = {
        let state = state.clone();
        let search = search.clone();
        move || {
            let st = state.borrow();
            let query = query_of(&search);
            for (row, item) in &st.rows {
                let show = item.as_ref().map(|i| item_matches(i, &query)).unwrap_or(true);
                row.set_visible(show);
            }
        }
    };

    let update_count = {
        let count = count.clone();
        let state = state.clone();
        let search = search.clone();
        move || {
            let st = state.borrow();
            let query = query_of(&search);
            let total = st.items.len();
            if query.is_empty() {
                count.set_label(&format!(
                    "{} {} · Enter/клик — вставить · Ctrl+Del — удалить",
                    total,
                    plural_items(total)
                ));
            } else {
                let vis = vis_rows(&st, &query).len();
                count.set_label(&format!("{} из {} · Enter/клик — вставить", vis, total));
            }
        }
    };

    let scroll_to_row: Shared<dyn Fn(&gtk4::ListBoxRow)> = {
        let listbox = listbox.clone();
        let scroll = scroll.clone();
        Rc::new(move |row: &gtk4::ListBoxRow| {
            let Some(bounds) = row.compute_bounds(&listbox) else { return };
            let adj = scroll.vadjustment();
            let top = bounds.y() as f64;
            let bottom = top + bounds.height() as f64;
            if top < adj.value() {
                adj.set_value(top);
            } else if bottom > adj.value() + adj.page_size() {
                adj.set_value(bottom - adj.page_size());
            }
        })
    };

    let select_first = {
        let state = state.clone();
        let search = search.clone();
        let listbox = listbox.clone();
        let scroll_to_row = scroll_to_row.clone();
        move || {
            let st = state.borrow();
            let query = query_of(&search);
            let rows = vis_rows(&st, &query);
            if let Some(first) = rows.first() {
                listbox.select_row(Some(first));
                scroll_to_row(first);
            }
        }
    };

    // ---- row construction ------------------------------------------------------
    let make_row = {
        move |st: &mut State, item: Option<Rc<ClipItem>>| -> gtk4::ListBoxRow {
            let row = gtk4::ListBoxRow::new();
            row.add_css_class("clipboard-row");
            let Some(item) = item else {
                row.set_selectable(false);
                row.set_activatable(false);
                let empty = gtk4::Label::new(Some("История пока пуста"));
                empty.add_css_class("clip-title");
                empty.set_xalign(0.5);
                empty.set_margin_top(22);
                empty.set_margin_bottom(22);
                row.set_child(Some(&empty));
                return row;
            };

            let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            hbox.add_css_class("clip-item");
            if let Some(ext) = item.image_ext.clone() {
                let pic = gtk4::Picture::new();
                pic.add_css_class("clip-image");
                pic.set_content_fit(gtk4::ContentFit::Contain);
                pic.set_can_shrink(true);
                pic.set_size_request(84, 52);
                hbox.append(&pic);
                st.pictures.insert(item.id.clone(), pic);
                let _ = st.image_tx.send((item.id.clone(), ext));
            } else {
                let icon = gtk4::Label::new(Some(if item.is_binary { "󰋩" } else { "󰈙" }));
                icon.add_css_class("clip-icon");
                hbox.append(&icon);
            }

            let text_box = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            text_box.set_hexpand(true);
            text_box.set_valign(gtk4::Align::Center);
            let title = gtk4::Label::new(Some(&item.title));
            title.add_css_class("clip-title");
            title.set_xalign(0.0);
            title.set_ellipsize(pango::EllipsizeMode::End);
            title.set_single_line_mode(true);
            title.set_max_width_chars(72);
            text_box.append(&title);
            if item.is_binary {
                let subtitle = gtk4::Label::new(Some(&item.subtitle));
                subtitle.add_css_class("clip-subtitle");
                subtitle.set_xalign(0.0);
                subtitle.set_ellipsize(pango::EllipsizeMode::End);
                subtitle.set_single_line_mode(true);
                text_box.append(&subtitle);
            }
            hbox.append(&text_box);
            row.set_child(Some(&hbox));
            row
        }
    };

    let reload_items: Shared<dyn Fn()> = {
        let state = state.clone();
        let listbox = listbox.clone();
        let update_count = update_count.clone();
        let select_first = select_first.clone();
        let apply_filter = apply_filter.clone();
        Rc::new(move || {
            {
                let mut st = state.borrow_mut();
                while let Some(child) = listbox.first_child() {
                    listbox.remove(&child);
                }
                st.rows.clear();
                st.pictures.clear();
                st.items = load_items();

                if st.items.is_empty() {
                    let row = make_row(&mut st, None);
                    listbox.append(&row);
                    st.rows.push((row, None));
                } else {
                    let items = st.items.clone();
                    for item in items {
                        let row = make_row(&mut st, Some(item.clone()));
                        listbox.append(&row);
                        st.rows.push((row, Some(item)));
                    }
                }
            }
            update_count();
            apply_filter();
            let select_first = select_first.clone();
            glib::idle_add_local_once(move || select_first());
        })
    };

    // ---- choose / finish ---------------------------------------------------------
    let finish: Shared<dyn Fn(bool)> = {
        let win = win.clone();
        let state = state.clone();
        let main_loop = main_loop.clone();
        Rc::new(move |paste: bool| {
            {
                let mut st = state.borrow_mut();
                if st.done {
                    return;
                }
                st.done = true;
            }
            win.set_visible(false);
            if paste && std::env::var_os("CLIPBOARD_MENU_NO_PASTE").is_none() {
                let state2 = state.clone();
                let main_loop2 = main_loop.clone();
                glib::timeout_add_local_once(Duration::from_millis(140), move || {
                    paste_into(&state2.borrow().target);
                    main_loop2.quit();
                });
            } else {
                let main_loop = main_loop.clone();
                glib::idle_add_local_once(move || main_loop.quit());
            }
        })
    };

    let selected_row = {
        let state = state.clone();
        let search = search.clone();
        let listbox = listbox.clone();
        move || -> Option<(gtk4::ListBoxRow, Rc<ClipItem>)> {
            let st = state.borrow();
            let query = query_of(&search);
            if let Some(sel) = listbox.selected_row() {
                if let Some((row, Some(item))) = st.rows.iter().find(|(r, _)| *r == sel) {
                    if item_matches(item, &query) {
                        return Some((row.clone(), item.clone()));
                    }
                }
            }
            st.rows
                .iter()
                .find(|(_, item)| item.as_ref().map(|i| item_matches(i, &query)).unwrap_or(false))
                .and_then(|(r, item)| item.clone().map(|i| (r.clone(), i)))
        }
    };

    let choose: Shared<dyn Fn(Rc<ClipItem>)> = {
        let state = state.clone();
        let finish = finish.clone();
        Rc::new(move |item: Rc<ClipItem>| {
            if state.borrow().done {
                return;
            }
            finish(copy_item(&item));
        })
    };

    // ---- image results on main loop ----------------------------------------------
    {
        let state = state.clone();
        glib::spawn_future_local(async move {
            while let Ok((id, path)) = result_rx.recv().await {
                let st = state.borrow();
                if st.done {
                    continue;
                }
                if let Some(pic) = st.pictures.get(&id) {
                    if let Ok(tex) = gdk::Texture::from_file(&gio::File::for_path(&path)) {
                        pic.set_paintable(Some(&tex));
                    }
                }
            }
        });
    }

    // ---- signals -------------------------------------------------------------------
    {
        let apply_filter = apply_filter.clone();
        let update_count = update_count.clone();
        let select_first = select_first.clone();
        search.connect_changed(move |_| {
            apply_filter();
            update_count();
            let select_first = select_first.clone();
            glib::idle_add_local_once(move || select_first());
        });
    }

    {
        let state = state.clone();
        let choose = choose.clone();
        listbox.connect_row_activated(move |_, row| {
            let item = {
                let st = state.borrow();
                st.rows
                    .iter()
                    .find(|(r, _)| *r == *row)
                    .and_then(|(_, item)| item.clone())
            };
            if let Some(item) = item {
                choose(item);
            }
        });
    }

    // single click on a row chooses it (ListBox activates only on double-click)
    {
        let state = state.clone();
        let choose = choose.clone();
        let listbox2 = listbox.clone();
        let gesture = gtk4::GestureClick::new();
        gesture.set_button(0);
        gesture.connect_released(move |g, _n, _x, y| {
            if g.current_button() != 1 {
                return;
            }
            let item = listbox2
                .row_at_y(y as i32)
                .and_then(|row| {
                    let st = state.borrow();
                    st.rows
                        .iter()
                        .find(|(r, _)| *r == row)
                        .and_then(|(_, item)| item.clone())
                });
            if let Some(item) = item {
                choose(item);
            }
        });
        listbox.add_controller(gesture);
    }

    {
        let finish = finish.clone();
        let state = state.clone();
        let search = search.clone();
        let listbox = listbox.clone();
        let scroll_to_row = scroll_to_row.clone();
        let selected_row = selected_row.clone();
        let choose = choose.clone();
        let apply_filter = apply_filter.clone();
        let update_count = update_count.clone();
        let select_first = select_first.clone();
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, modifier| {
            if key == gdk::Key::Escape {
                finish(false);
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
                if let Some((_, item)) = selected_row() {
                    choose(item);
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::BackSpace && search.text().is_empty() {
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Down || key == gdk::Key::Up {
                let dir: i32 = if key == gdk::Key::Down { 1 } else { -1 };
                let st = state.borrow();
                let query = query_of(&search);
                let rows = vis_rows(&st, &query);
                drop(st);
                if rows.is_empty() {
                    return glib::Propagation::Stop;
                }
                let cur = listbox.selected_row();
                let idx = match cur {
                    Some(c) => rows
                        .iter()
                        .position(|r| *r == c)
                        .map(|i| (i as i32 + dir).clamp(0, rows.len() as i32 - 1) as usize)
                        .unwrap_or(if dir > 0 { 0 } else { rows.len() - 1 }),
                    None => {
                        if dir > 0 {
                            0
                        } else {
                            rows.len() - 1
                        }
                    }
                };
                listbox.select_row(Some(&rows[idx]));
                scroll_to_row(&rows[idx]);
                rows[idx].grab_focus();
                search.grab_focus();
                return glib::Propagation::Stop;
            }
            if (key == gdk::Key::Delete || key == gdk::Key::KP_Delete)
                && modifier.contains(gdk::ModifierType::CONTROL_MASK)
            {
                if let Some((row, item)) = selected_row() {
                    let mut input = item.raw.clone();
                    input.push('\n');
                    let _ = Command::new("cliphist")
                        .arg("delete")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .and_then(|mut c| {
                            if let Some(mut si) = c.stdin.take() {
                                let _ = si.write_all(input.as_bytes());
                            }
                            c.wait()
                        });
                    if let Some(ext) = &item.image_ext {
                        let _ = std::fs::remove_file(
                            cache_dir().join(format!("{}.{}", item.id, ext)),
                        );
                    }
                    {
                        let mut st = state.borrow_mut();
                        st.rows.retain(|(r, _)| *r != row);
                        st.items.retain(|i| i.id != item.id);
                        st.pictures.remove(&item.id);
                    }
                    listbox.remove(&row);
                    update_count();
                    apply_filter();
                    let sf = select_first.clone();
                    glib::idle_add_local_once(move || sf());
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        win.add_controller(keys);
    }

    {
        let state = state.clone();
        let reload_items = reload_items.clone();
        clear_button.connect_clicked(move |btn| {
            {
                let mut st = state.borrow_mut();
                if !st.clear_armed {
                    st.clear_armed = true;
                    btn.add_css_class("confirm");
                    btn.set_label("Нажми ещё раз");
                    let btn2 = btn.clone();
                    let state2 = state.clone();
                    glib::timeout_add_local_once(Duration::from_millis(2200), move || {
                        let mut st = state2.borrow_mut();
                        if st.clear_armed {
                            st.clear_armed = false;
                            btn2.remove_css_class("confirm");
                            btn2.set_label("Очистить историю");
                        }
                    });
                    return;
                }
                st.clear_armed = false;
            }
            btn.remove_css_class("confirm");
            btn.set_label("Очистить историю");
            let _ = Command::new("cliphist")
                .arg("wipe")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = std::fs::remove_dir_all(cache_dir());
            reload_items();
        });
    }

    {
        let state = state.clone();
        let main_loop = main_loop.clone();
        win.connect_close_request(move |_| {
            if !state.borrow().done {
                state.borrow_mut().done = true;
                let main_loop = main_loop.clone();
                glib::idle_add_local_once(move || main_loop.quit());
            }
            glib::Propagation::Proceed
        });
    }

    if timing_enabled { eprintln!("t+{:>4?} before present", boot.elapsed()); }
    win.present();
    if timing_enabled { eprintln!("t+{:>4?} after present", boot.elapsed()); }
    let boot2 = boot;
    glib::idle_add_local_once(move || {
        if timing_enabled { eprintln!("t+{:>4?} first idle", boot2.elapsed()); }
    });
    reload_items();
    if timing_enabled { eprintln!("t+{:>4?} after reload_items", boot.elapsed()); }
    let search2 = search.clone();
    glib::idle_add_local_once(move || {
        search2.grab_focus();
    });
}
