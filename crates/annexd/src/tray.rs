//! The tray icon (PLAN 4.3): a StatusNotifierItem whose icon shows the state, with a menu
//! (com.canonical.dbusmenu) to see it in words, disconnect, and quit. Without a session bus or a
//! tray annexd works the same, just without the icon.
//!
//! The icons are theme icons (`dist/icons`), so Plasma recolours them to the panel. `ANNEX_ICONS`
//! (debugging) names that directory when the package isn't installed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tracing::{debug, warn};
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, Variant, fdo};

use crate::notify::escape;
use crate::status::{Command, Mode, Status, Viewer};

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// How often the menu's numbers change while a device is connected.
const MEASURE_EVERY: Duration = Duration::from_secs(1);

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait Watcher {
    fn register_status_notifier_item(&self, service: &str) -> zbus::Result<()>;
}

type State = Arc<Mutex<Status>>;

struct Item {
    state: State,
    icons: String,
}

/// Icon pixels, `(width, height, ARGB)`: always empty, the icons have names.
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

#[zbus::interface(name = "org.kde.StatusNotifierItem", introspection_docs = false)]
impl Item {
    #[zbus(property(emits_changed_signal = "const"))]
    fn category(&self) -> &str {
        "Hardware"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn id(&self) -> &str {
        "annexd"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn title(&self) -> &str {
        "annex"
    }

    /// Never Passive: Plasma would hide the icon, and "not connected" is worth seeing.
    #[zbus(property(emits_changed_signal = "false"))]
    fn status(&self) -> &str {
        item_status(&self.state.lock().unwrap())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn icon_name(&self) -> &str {
        self.state.lock().unwrap().icon()
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn attention_icon_name(&self) -> &str {
        self.state.lock().unwrap().icon()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_theme_path(&self) -> &str {
        &self.icons
    }

    /// Icon, pixels, title, text (which may hold markup).
    #[zbus(property(emits_changed_signal = "false"))]
    fn tool_tip(&self) -> (String, Pixmaps, String, String) {
        let title = escape(&self.state.lock().unwrap().title());
        (String::new(), Vec::new(), "annex".into(), title)
    }

    /// A left click opens the menu too.
    #[zbus(property(emits_changed_signal = "const"))]
    fn item_is_menu(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    #[zbus(signal)]
    async fn new_icon(e: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_attention_icon(e: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(e: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_status(e: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

fn item_status(s: &Status) -> &'static str {
    if s.pairing() {
        "NeedsAttention"
    } else {
        "Active"
    }
}

type Props = HashMap<&'static str, Variant<'static>>;

// The menu's entries. They never change, only their properties do, so there is one layout.
const ROOT: i32 = 0;
const TITLE: i32 = 1;
const DETAIL: i32 = 2;
const TOGGLE: i32 = 4;
const QUIT: i32 = 6;
const ENTRIES: [i32; 6] = [TITLE, DETAIL, 3, TOGGLE, 5, QUIT];

/// `None` for an id that isn't in the menu.
fn props(id: i32, s: &Status) -> Option<Props> {
    // An underscore marks the next letter as a shortcut; names may contain some.
    let label = |l: &str| ("label", Variant::from(l.replace('_', "__")));
    let icon = |i: &'static str| ("icon-name", Variant::from(i));
    let off = ("enabled", Variant::from(false));
    Some(HashMap::from_iter(match id {
        ROOT => vec![("children-display", Variant::from("submenu"))],
        TITLE => vec![label(&s.title()), icon(s.icon()), off],
        DETAIL => vec![label(&s.detail(Instant::now())), off],
        TOGGLE => {
            let (text, command) = s.toggle();
            let i = if command == Command::Resume {
                "network-connect"
            } else {
                "network-disconnect"
            };
            vec![label(text), icon(i)]
        }
        QUIT => vec![label("Quit"), icon("application-exit")],
        3 | 5 => vec![("type", Variant::from("separator"))],
        _ => return None,
    }))
}

struct Menu {
    state: State,
    icons: String,
    commands: UnboundedSender<Command>,
}

impl Menu {
    fn clicked(&self, id: i32) {
        let command = match id {
            TOGGLE => self.state.lock().unwrap().toggle().1,
            QUIT => Command::Quit,
            _ => return,
        };
        debug!(?command, "tray menu");
        let _ = self.commands.send(command);
    }
}

/// An entry, its properties, its children.
type Layout = (i32, Props, Vec<Variant<'static>>);

#[zbus::interface(name = "com.canonical.dbusmenu", introspection_docs = false)]
impl Menu {
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_theme_path(&self) -> Vec<&str> {
        vec![&self.icons]
    }

    /// Answers with every property, whatever `names` asks for (allowed, and they are few).
    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        let _ = names;
        let s = self.state.lock().unwrap();
        let root = props(parent, &s).ok_or_else(|| no_entry(parent))?;
        let children = if parent == ROOT && depth != 0 {
            ENTRIES
                .iter()
                .filter_map(|&id| Some((id, props(id, &s)?, Vec::<Variant<'static>>::new())))
                .map(Variant::from)
                .collect()
        } else {
            Vec::new()
        };
        Ok((1, (parent, root, children)))
    }

    fn get_group_properties(&self, ids: Vec<i32>, names: Vec<String>) -> Vec<(i32, Props)> {
        let _ = names;
        let s = self.state.lock().unwrap();
        let all = || std::iter::once(ROOT).chain(ENTRIES).collect();
        let ids: Vec<i32> = if ids.is_empty() { all() } else { ids };
        ids.into_iter()
            .filter_map(|id| Some((id, props(id, &s)?)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> fdo::Result<Variant<'static>> {
        props(id, &self.state.lock().unwrap())
            .and_then(|mut p| p.remove(name.as_str()))
            .ok_or_else(|| no_entry(id))
    }

    fn event(&self, id: i32, event: String, data: Variant<'_>, timestamp: u32) {
        let _ = (data, timestamp);
        if event == "clicked" {
            self.clicked(id);
        }
    }

    fn event_group(&self, events: Vec<(i32, String, Variant<'_>, u32)>) -> Vec<i32> {
        for (id, event, data, timestamp) in events {
            self.event(id, event, data, timestamp);
        }
        Vec::new()
    }

    /// The host has what it needs: changes are sent as they happen.
    fn about_to_show(&self, id: i32) -> bool {
        let _ = id;
        false
    }

    #[zbus(out_args("updates_needed", "id_errors"))]
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let _ = ids;
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn items_properties_updated(
        e: &SignalEmitter<'_>,
        updated: &[(i32, Props)],
        removed: &[(i32, Vec<String>)],
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn layout_updated(e: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

fn no_entry(id: i32) -> fdo::Error {
    fdo::Error::InvalidArgs(format!("no menu entry or property for {id}"))
}

/// Show the icon until annexd exits.
pub fn spawn(
    mode: watch::Receiver<Mode>,
    viewer: watch::Receiver<Viewer>,
    commands: UnboundedSender<Command>,
) {
    tokio::spawn(async move {
        if let Err(e) = run(mode, viewer, commands).await {
            warn!("no tray icon: {e}");
        }
    });
}

async fn run(
    mut mode: watch::Receiver<Mode>,
    mut viewer: watch::Receiver<Viewer>,
    commands: UnboundedSender<Command>,
) -> zbus::Result<()> {
    let first = Status::new(
        *mode.borrow_and_update(),
        viewer.borrow_and_update().clone(),
    );
    let state: State = Arc::new(Mutex::new(first));
    let icons = std::env::var("ANNEX_ICONS").unwrap_or_default();
    let conn = zbus::connection::Builder::session()
        .serve_at(
            ITEM_PATH,
            Item {
                state: state.clone(),
                icons: icons.clone(),
            },
        )
        .serve_at(
            MENU_PATH,
            Menu {
                state: state.clone(),
                icons,
                commands,
            },
        )
        .build()
        .await?;
    let item = SignalEmitter::new(&conn, ITEM_PATH)?;
    let menu = SignalEmitter::new(&conn, MENU_PATH)?;

    // The watcher may start after annexd, and forgets its items when it restarts: register
    // whenever it appears.
    let bus = fdo::DBusProxy::new(&conn).await?;
    let mut owners = bus
        .receive_name_owner_changed_with_args(&[(0, WATCHER)])
        .await?;
    register(&conn).await;

    let mut tick = tokio::time::interval(MEASURE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let connected = state.lock().unwrap().connected();
        tokio::select! {
            r = mode.changed() => {
                if r.is_err() {
                    return Ok(()); // annexd exits
                }
                state.lock().unwrap().set_mode(*mode.borrow_and_update());
            }
            r = viewer.changed() => {
                if r.is_err() {
                    return Ok(());
                }
                state.lock().unwrap().set_viewer(viewer.borrow_and_update().clone());
            }
            Some(o) = owners.next() => {
                if o.args()?.new_owner().is_some() {
                    register(&conn).await;
                }
                continue;
            }
            _ = tick.tick(), if connected => {
                let detail = {
                    let mut s = state.lock().unwrap();
                    s.measure(Instant::now());
                    props(DETAIL, &s)
                };
                let changed: Vec<_> = detail.map(|p| (DETAIL, p)).into_iter().collect();
                Menu::items_properties_updated(&menu, &changed, &[]).await?;
                continue;
            }
        }
        let (status, changed) = {
            let s = state.lock().unwrap();
            let changed: Vec<_> = [TITLE, DETAIL, TOGGLE]
                .into_iter()
                .filter_map(|id| Some((id, props(id, &s)?)))
                .collect();
            (item_status(&s), changed)
        };
        Item::new_icon(&item).await?;
        Item::new_attention_icon(&item).await?;
        Item::new_tool_tip(&item).await?;
        Item::new_status(&item, status).await?;
        Menu::items_properties_updated(&menu, &changed, &[]).await?;
    }
}

/// Failing is normal: no tray yet, or a desktop without one.
async fn register(conn: &zbus::Connection) {
    let r = async {
        let name = conn
            .unique_name()
            .map(|n| n.to_string())
            .unwrap_or_default();
        WatcherProxy::new(conn)
            .await?
            .register_status_notifier_item(&name)
            .await
    };
    match r.await {
        Ok(()) => debug!("tray icon registered"),
        Err(e) => debug!("no tray yet: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_has_properties_and_only_those() {
        let s = Status::new(Mode::On, Viewer::None);
        assert!(ENTRIES.iter().all(|&id| props(id, &s).is_some()));
        assert!(props(99, &s).is_none());
    }

    #[test]
    fn underscores_in_device_names_are_not_shortcuts() {
        let viewer = Viewer::Pairing {
            device: "my_rt".into(),
            code: 7,
        };
        let s = Status::new(Mode::On, viewer);
        let p = props(TITLE, &s).unwrap();
        assert_eq!(p["label"], Variant::from("my__rt wants to pair"));
        assert_eq!(item_status(&s), "NeedsAttention");
    }
}
