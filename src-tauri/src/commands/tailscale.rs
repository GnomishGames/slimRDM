//! Keeps groups in step with the devices on the user's tailnet, as reported by
//! the local Tailscale client.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::connections::{load_store, save_store};
use crate::store::{
    new_id, now_ts, AppStore, AuthType, Connection, ConnectionType, Group, SyncedFields, TailscaleLink,
    TailscaleNetwork,
};

const CLI_TIMEOUT: Duration = Duration::from_secs(10);

/// Devices that have nothing to connect to.
const SKIPPED_OS: [&str; 3] = ["android", "ios", "tvos"];
/// Mullvad exit nodes are listed as peers, by the hundred.
const MULLVAD_TAG: &str = "tag:mullvad-exit-node";

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: String,
    #[serde(default)]
    current_tailnet: Option<CurrentTailnet>,
    #[serde(default)]
    peer: Option<HashMap<String, Peer>>,
}

#[derive(Deserialize)]
struct CurrentTailnet {
    #[serde(rename = "StableID", default)]
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Peer {
    #[serde(rename = "ID")]
    id: String,
    #[serde(default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(rename = "TailscaleIPs", default)]
    ips: Option<Vec<String>>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    last_seen: String,
}

#[derive(Debug, Clone)]
struct Device {
    id: String,
    name: String,
    dns_name: String,
    ips: Vec<String>,
    tags: Vec<String>,
    windows: bool,
    online: bool,
}

impl Device {
    fn from_peer(peer: Peer) -> Option<Self> {
        let os = peer.os.to_lowercase();
        let tags = peer.tags.unwrap_or_default();
        let ips = peer.ips.unwrap_or_default();
        if tags.iter().any(|t| t == MULLVAD_TAG) || SKIPPED_OS.contains(&os.as_str()) || ips.is_empty() {
            return None;
        }
        let dns_name = peer.dns_name.trim_end_matches('.').to_lowercase();
        let short = dns_name.split('.').next().unwrap_or_default();
        Some(Self {
            name: if short.is_empty() { peer.host_name } else { short.to_string() },
            id: peer.id,
            dns_name,
            ips,
            tags,
            windows: os == "windows",
            online: peer.online,
        })
    }

    fn is_host(&self, host: &str) -> bool {
        let host = host.trim().trim_end_matches('.').to_lowercase();
        !host.is_empty()
            && (host == self.name.to_lowercase()
                || host == self.dns_name
                || self.ips.contains(&host))
    }

    fn belongs_in(&self, group: &Group) -> bool {
        group.tailscale_tags.is_empty() || self.tags.iter().any(|t| group.tailscale_tags.contains(t))
    }

    /// The address rather than the name: it survives a rename and works without MagicDNS.
    fn fields(&self) -> SyncedFields {
        SyncedFields { label: self.name.clone(), host: self.ips[0].clone() }
    }
}

struct Tailnet {
    network: TailscaleNetwork,
    /// Every peer, including those that get no connection.
    peer_ids: HashSet<String>,
    devices: Vec<Device>,
}

impl From<Status> for Tailnet {
    fn from(status: Status) -> Self {
        let peers = status.peer.unwrap_or_default();
        let peer_ids = peers.values().map(|p| p.id.clone()).collect();
        let mut devices: Vec<_> = peers.into_values().filter_map(Device::from_peer).collect();
        devices.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        let network = TailscaleNetwork {
            id: status.current_tailnet.map(|t| t.id).unwrap_or_default(),
            suffix: status.magic_dns_suffix,
        };
        Self { network, peer_ids, devices }
    }
}

impl Tailnet {
    fn is(&self, other: &TailscaleNetwork) -> bool {
        if self.network.id.is_empty() || other.id.is_empty() {
            self.network.suffix == other.suffix
        } else {
            self.network.id == other.id
        }
    }

    fn syncs(&self, group: &Group) -> bool {
        group.tailscale_sync && group.tailscale_network.as_ref().is_some_and(|n| self.is(n))
    }

    /// Node IDs alone are not enough: Headscale numbers its nodes 1, 2, 3…
    fn has(&self, link: &TailscaleLink, device: &Device) -> bool {
        link.tailnet == self.network.suffix && link.node_id == device.id
    }
}

/// Ties each synced group to one network. Otherwise signing in to another would
/// add its devices to the group, and give them the group's login.
fn follow_networks(store: &mut AppStore, tailnet: &Tailnet) -> bool {
    let mut changed = false;
    let current = &tailnet.network;
    for group in store.groups.iter_mut().filter(|g| g.tailscale_sync) {
        let mut links: Vec<_> = store
            .connections
            .iter_mut()
            .filter(|c| c.group_id.as_ref() == Some(&group.id))
            .filter_map(|c| c.tailscale.as_mut())
            .collect();
        let mut network = group.tailscale_network.clone().unwrap_or_else(|| match links.first() {
            // Synced before the network was recorded.
            Some(link) => TailscaleNetwork { id: String::new(), suffix: link.tailnet.clone() },
            None => current.clone(),
        });
        if tailnet.is(&network) {
            // The network may have been renamed.
            for link in links.iter_mut().filter(|l| l.tailnet == network.suffix && l.tailnet != current.suffix) {
                link.tailnet = current.suffix.clone();
                changed = true;
            }
            network = current.clone();
        }
        if group.tailscale_network.as_ref() != Some(&network) {
            group.tailscale_network = Some(network);
            changed = true;
        }
    }
    changed
}

/// Applies the tailnet to the groups that follow it. Returns whether anything changed.
fn apply(store: &mut AppStore, tailnet: &Tailnet) -> bool {
    let mut changed = follow_networks(store, tailnet);
    let suffix = &tailnet.network.suffix;
    let groups: Vec<_> = store.groups.iter().filter(|g| tailnet.syncs(g)).cloned().collect();
    for group in groups {
        for device in &tailnet.devices {
            let wanted = device.belongs_in(&group);
            let mut present = false;
            for conn in store.connections.iter_mut() {
                if conn.group_id.as_ref() != Some(&group.id) {
                    continue;
                }
                match &conn.tailscale {
                    Some(link) if tailnet.has(link, device) => {}
                    None if wanted && conn.connection_type != ConnectionType::Trm && device.is_host(&conn.host) => {
                        conn.tailscale = Some(TailscaleLink {
                            node_id: device.id.clone(),
                            tailnet: suffix.clone(),
                            synced: None,
                            edited: false,
                        });
                        changed = true;
                    }
                    _ => continue,
                }
                present = true;
                changed |= refresh(conn, device);
            }
            if wanted && !present && !group.tailscale_ignored.contains(&device.id) {
                store.connections.push(connection_for(device, &group.id, group.username.as_deref(), suffix));
                changed = true;
            }
        }
    }
    remove_departed(store, tailnet) || changed
}

/// Follows a device's name and address, except where the user has set their own.
fn refresh(conn: &mut Connection, device: &Device) -> bool {
    let current = device.fields();
    let link = conn.tailscale.as_mut();
    let Some(synced) = link.and_then(|l| l.synced.as_mut()).filter(|s| **s != current) else {
        return false;
    };
    if conn.label == synced.label {
        conn.label = current.label.clone();
    }
    if conn.host == synced.host {
        conn.host = current.host.clone();
    }
    *synced = current;
    true
}

/// Drops connections whose device has left the tailnet or lacks the group's
/// tags, if the sync made them and the user has not touched them.
fn remove_departed(store: &mut AppStore, tailnet: &Tailnet) -> bool {
    // A client that has not loaded its peers yet looks like an empty tailnet.
    if tailnet.peer_ids.is_empty() {
        return false;
    }
    let synced_groups: HashMap<_, _> =
        store.groups.iter().filter(|g| tailnet.syncs(g)).map(|g| (&g.id, g)).collect();
    let jump_hosts: HashSet<_> = store
        .connections
        .iter()
        .filter_map(|c| c.jump_host_id.clone())
        .chain(store.tunnel_configs.iter().map(|t| t.jump_host_id.clone()))
        .collect();
    let before = store.connections.len();
    store.connections.retain(|conn| {
        let Some(link) = &conn.tailscale else { return true };
        let Some(group) = conn.group_id.as_ref().and_then(|g| synced_groups.get(g)) else { return true };
        let unwanted = tailnet.devices.iter().any(|d| d.id == link.node_id && !d.belongs_in(group));
        link.synced.is_none()
            || link.edited
            // Signed in to another tailnet: these devices are out of sight, not gone.
            || link.tailnet != tailnet.network.suffix
            || (tailnet.peer_ids.contains(&link.node_id) && !unwanted)
            || jump_hosts.contains(&conn.id)
    });
    store.connections.len() != before
}

fn connection_for(device: &Device, group_id: &str, username: Option<&str>, tailnet: &str) -> Connection {
    let synced = device.fields();
    let (connection_type, port) = if device.windows {
        (ConnectionType::Rdp, 3389)
    } else {
        (ConnectionType::Ssh, 22)
    };
    Connection {
        id: new_id(),
        label: synced.label.clone(),
        host: synced.host.clone(),
        port,
        username: username.unwrap_or_default().to_string(),
        connection_type,
        group_id: Some(group_id.to_string()),
        auth_type: AuthType::Password,
        private_key_path: None,
        credential_ref: None,
        notes: None,
        tags: vec![],
        created_at: now_ts(),
        last_connected: None,
        use_group_credentials: true,
        jump_host_id: None,
        working_directory: None,
        shell_path: None,
        startup_commands: None,
        auto_connect: false,
        log_sessions: Default::default(),
        allow_legacy_crypto: false,
        tailscale: Some(TailscaleLink {
            node_id: device.id.clone(),
            tailnet: tailnet.to_string(),
            synced: Some(synced),
            edited: false,
        }),
    }
}

/// Keeps the sync from putting back a device the user took out of its group.
pub(crate) fn ignore_device(store: &mut AppStore, conn: &Connection) {
    let Some(link) = &conn.tailscale else { return };
    if let Some(group) = store.groups.iter_mut().find(|g| Some(&g.id) == conn.group_id.as_ref()) {
        if group.tailscale_sync && !group.tailscale_ignored.contains(&link.node_id) {
            group.tailscale_ignored.push(link.node_id.clone());
        }
    }
}

/// The link to store for a connection the user is saving. The backend owns it.
pub(crate) fn link_after_edit(old: &Connection, new: &Connection) -> Option<TailscaleLink> {
    let comparable = |c: &Connection| {
        serde_json::to_value(Connection { tailscale: None, last_connected: None, ..c.clone() }).ok()
    };
    let mut link = old.tailscale.clone()?;
    link.edited |= comparable(old) != comparable(new);
    Some(link)
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientState {
    Running,
    /// Installed, but stopped or signed out.
    Stopped,
    Missing,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub state: ClientState,
    /// MagicDNS suffix of the network this computer is on.
    pub network: Option<String>,
    /// Whether each device on it is online, by node ID.
    pub online: HashMap<String, bool>,
    /// Every tag in use on it.
    pub tags: BTreeSet<String>,
    pub changed: bool,
}

fn cli_candidates() -> Vec<PathBuf> {
    #[cfg(windows)]
    let installed = std::env::var_os("ProgramFiles")
        .map(|dir| PathBuf::from(dir).join("Tailscale").join("tailscale.exe"));
    #[cfg(target_os = "macos")]
    let installed = Some(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let installed: Option<PathBuf> = None;
    installed.into_iter().chain([PathBuf::from("tailscale")]).collect()
}

/// `None` when Tailscale is not installed.
async fn read_status() -> Result<Option<Status>, String> {
    for path in cli_candidates() {
        let mut cmd = tokio::process::Command::new(&path);
        cmd.args(["status", "--json"]).stdin(Stdio::null()).kill_on_drop(true);
        // Without this the macOS app binary opens its window instead.
        #[cfg(target_os = "macos")]
        cmd.env("TAILSCALE_BE_CLI", "1");
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let output = match tokio::time::timeout(CLI_TIMEOUT, cmd.output()).await {
            Err(_) => return Err("Tailscale did not respond".into()),
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(Err(e)) => return Err(format!("Could not run Tailscale: {e}")),
            Ok(Ok(output)) => output,
        };
        return serde_json::from_slice(&output.stdout).map(Some).map_err(|_| {
            format!("Could not read Tailscale status: {}", String::from_utf8_lossy(&output.stderr).trim())
        });
    }
    Ok(None)
}

pub(crate) async fn current_network() -> Option<TailscaleNetwork> {
    let status = read_status().await.ok().flatten()?;
    (status.backend_state == "Running").then(|| Tailnet::from(status).network)
}

#[tauri::command]
pub async fn sync_tailscale(app: tauri::AppHandle) -> Result<SyncResult, String> {
    let idle = |state| SyncResult { state, network: None, online: HashMap::new(), tags: BTreeSet::new(), changed: false };
    let Some(status) = read_status().await? else {
        return Ok(idle(ClientState::Missing));
    };
    if status.backend_state != "Running" {
        return Ok(idle(ClientState::Stopped));
    }
    let tailnet = Tailnet::from(status);
    let mut store = load_store(&app).map_err(|e| e.to_string())?;
    let changed = apply(&mut store, &tailnet);
    if changed {
        save_store(&app, &store).map_err(|e| e.to_string())?;
    }
    Ok(SyncResult {
        state: ClientState::Running,
        network: Some(tailnet.network.suffix),
        tags: tailnet.devices.iter().flat_map(|d| d.tags.clone()).collect(),
        online: tailnet.devices.into_iter().map(|d| (d.id, d.online)).collect(),
        changed,
    })
}

/// The address to dial for `host`: normally `host` itself. A name that does not
/// resolve here, as when MagicDNS is off, becomes its device's Tailscale address
/// if a synced group has a connection for it.
pub(crate) async fn dial_host(app: &tauri::AppHandle, host: &str, port: u16) -> String {
    let Ok(store) = load_store(app) else { return host.into() };
    if links_to(&store, host).next().is_none() || tokio::net::lookup_host((host, port)).await.is_ok() {
        return host.into();
    }
    match read_status().await {
        Ok(Some(status)) if status.backend_state == "Running" => {
            if let Some(ip) = linked_address(&store, &Tailnet::from(status), host) {
                log::info!("[tailscale] {host} does not resolve, using {ip}");
                return ip;
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("[tailscale] no address for {host}: {e}"),
    }
    host.into()
}

/// The devices that connections to `host` are linked to, in groups that sync.
fn links_to<'a>(store: &'a AppStore, host: &'a str) -> impl Iterator<Item = &'a TailscaleLink> {
    store
        .connections
        .iter()
        .filter(move |c| c.host == host)
        .filter(|c| store.groups.iter().any(|g| g.tailscale_sync && Some(&g.id) == c.group_id.as_ref()))
        .filter_map(|c| c.tailscale.as_ref())
}

/// A saved login is sent to this address, so the name, the link and the tailnet
/// must all agree: a link outlives a change of host, and names repeat across tailnets.
fn linked_address(store: &AppStore, tailnet: &Tailnet, host: &str) -> Option<String> {
    let device = tailnet
        .devices
        .iter()
        .find(|d| d.is_host(host) && links_to(store, host).any(|l| tailnet.has(l, d)))?;
    device.ips.first().cloned()
}

/// Adds to `error` what Tailscale knows about why `host` could not be reached,
/// if that is the tailnet address of a device in a synced group.
pub(crate) async fn explain(app: &tauri::AppHandle, host: &str, error: String) -> String {
    let Ok(store) = load_store(app) else { return error };
    let Some(link) = links_to(&store, host).find(|l| is_tailnet_host(host, l)) else { return error };
    let reason = match read_status().await {
        Ok(None) => Some("Tailscale isn't installed on this computer".to_string()),
        Ok(Some(status)) => unreachable_reason(&status, link, Utc::now()),
        Err(_) => None,
    };
    match reason {
        Some(reason) => format!("{error}. {reason}"),
        None => error,
    }
}

/// A linked connection may have been pointed at a LAN address since, and
/// Tailscale has no bearing on that.
fn is_tailnet_host(host: &str, link: &TailscaleLink) -> bool {
    let host = host.trim_end_matches('.').to_lowercase();
    match host.parse() {
        Ok(IpAddr::V4(ip)) => matches!(ip.octets(), [100, 64..=127, ..]),
        Ok(IpAddr::V6(ip)) => matches!(ip.segments(), [0xfd7a, 0x115c, 0xa1e0, ..]),
        Err(_) => !host.contains('.') || host.ends_with(&format!(".{}", link.tailnet)),
    }
}

fn unreachable_reason(status: &Status, link: &TailscaleLink, now: DateTime<Utc>) -> Option<String> {
    match status.backend_state.as_str() {
        "Running" => {}
        "Starting" => return Some("Tailscale is still starting".into()),
        "NeedsLogin" => return Some("Tailscale is signed out on this computer".into()),
        _ => return Some("Tailscale is stopped on this computer".into()),
    }
    let (theirs, ours) = (&link.tailnet, &status.magic_dns_suffix);
    if theirs != ours {
        return Some(format!("This device is on the Tailscale network {theirs}, but this computer is on {ours}"));
    }
    // No peers at all means they have not loaded yet.
    let peers = status.peer.as_ref().filter(|p| !p.is_empty())?;
    let Some(peer) = peers.values().find(|p| p.id == link.node_id) else {
        return Some(format!("This device is no longer on the Tailscale network {theirs}"));
    };
    if peer.online {
        return None;
    }
    let seen = DateTime::parse_from_rfc3339(&peer.last_seen).ok().filter(|t| t.timestamp() > 0);
    Some(match seen {
        Some(seen) => format!("This device is offline in Tailscale, last seen {}", ago(now.signed_duration_since(seen))),
        None => "This device is offline in Tailscale".into(),
    })
}

fn ago(elapsed: chrono::Duration) -> String {
    let (n, unit) = match elapsed.num_minutes() {
        ..1 => return "just now".into(),
        m @ 1..60 => (m, "minute"),
        m @ 60..1440 => (m / 60, "hour"),
        m => (m / 1440, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = r#"{
        "BackendState": "Running",
        "MagicDNSSuffix": "tail1.ts.net",
        "Peer": {
            "k1": {"ID": "n1", "HostName": "web", "DNSName": "web.tail1.ts.net.", "OS": "linux",
                   "TailscaleIPs": ["100.64.0.1", "fd7a::1"], "Online": true},
            "k2": {"ID": "n2", "HostName": "DESK", "DNSName": "desk.tail1.ts.net.", "OS": "windows",
                   "TailscaleIPs": ["100.64.0.2"], "Tags": ["tag:server"], "Online": false},
            "k3": {"ID": "n3", "HostName": "Phone", "DNSName": "phone.tail1.ts.net.", "OS": "android",
                   "TailscaleIPs": ["100.64.0.3"], "Online": true},
            "k4": {"ID": "n4", "HostName": "se-sto", "DNSName": "se-sto.mullvad.ts.net.", "OS": "linux",
                   "TailscaleIPs": ["100.64.0.4"], "Tags": ["tag:mullvad-exit-node"], "Online": true}
        }
    }"#;

    fn tailnet() -> Tailnet {
        Tailnet::from(serde_json::from_str::<Status>(STATUS).unwrap())
    }

    fn without(id: &str) -> Tailnet {
        let mut t = tailnet();
        t.peer_ids.remove(id);
        t.devices.retain(|d| d.id != id);
        t
    }

    fn store() -> AppStore {
        let group: Group = serde_json::from_value(serde_json::json!({
            "id": "g", "name": "Servers", "username": "admin", "tailscaleSync": true
        }))
        .unwrap();
        AppStore { groups: vec![group], ..Default::default() }
    }

    fn synced_store() -> AppStore {
        let mut s = store();
        assert!(apply(&mut s, &tailnet()));
        s
    }

    fn by_node<'a>(s: &'a mut AppStore, id: &str) -> &'a mut Connection {
        s.connections.iter_mut().find(|c| c.tailscale.as_ref().is_some_and(|l| l.node_id == id)).unwrap()
    }

    fn labels(s: &AppStore) -> Vec<&str> {
        s.connections.iter().map(|c| c.label.as_str()).collect()
    }

    /// What `update_connection` does with an edit.
    fn edit(s: &mut AppStore, id: &str, change: impl FnOnce(&mut Connection)) {
        let conn = by_node(s, id);
        let old = conn.clone();
        change(conn);
        conn.tailscale = link_after_edit(&old, conn);
    }

    #[test]
    fn adds_each_device_with_the_group_login() {
        let mut s = synced_store();
        assert_eq!(labels(&s), ["desk", "web"]);

        let web = by_node(&mut s, "n1").clone();
        assert_eq!((web.host.as_str(), web.port), ("100.64.0.1", 22));
        assert_eq!(web.connection_type, ConnectionType::Ssh);
        assert_eq!(web.username, "admin");
        assert!(web.use_group_credentials);

        let desk = by_node(&mut s, "n2");
        assert_eq!((desk.connection_type.clone(), desk.port), (ConnectionType::Rdp, 3389));
    }

    #[test]
    fn a_second_sync_changes_nothing() {
        assert!(!apply(&mut synced_store(), &tailnet()));
    }

    #[test]
    fn groups_without_the_setting_are_left_alone() {
        let mut s = store();
        s.groups[0].tailscale_sync = false;
        assert!(!apply(&mut s, &tailnet()));
        assert!(s.connections.is_empty());
    }

    #[test]
    fn links_an_existing_connection_instead_of_duplicating_it() {
        for host in ["100.64.0.1", "web", "WEB.tail1.ts.net", "fd7a::1"] {
            let mut s = synced_store();
            let conn = by_node(&mut s, "n1");
            conn.tailscale = None;
            conn.label = "My web box".into();
            conn.host = host.into();

            assert!(apply(&mut s, &tailnet()));
            assert_eq!(labels(&s), ["desk", "My web box"], "{host}");

            // It is the user's own, so it stays when the device goes.
            assert!(!apply(&mut s, &without("n1")));
        }
    }

    #[test]
    fn follows_a_rename_but_keeps_the_users_own_name() {
        let mut renamed = tailnet();
        for d in &mut renamed.devices {
            d.name = format!("{}-new", d.name);
        }
        let mut s = synced_store();
        edit(&mut s, "n1", |c| c.label = "Shop".into());

        assert!(apply(&mut s, &renamed));
        assert_eq!(labels(&s), ["desk-new", "Shop"]);
    }

    #[test]
    fn removes_a_departed_device_only_if_untouched() {
        let mut s = synced_store();
        assert!(apply(&mut s, &without("n1")));
        assert_eq!(labels(&s), ["desk"]);

        let mut s = synced_store();
        edit(&mut s, "n1", |c| c.startup_commands = Some("htop".into()));
        assert!(!apply(&mut s, &without("n1")));

        let mut s = synced_store();
        let web = by_node(&mut s, "n1").id.clone();
        by_node(&mut s, "n2").jump_host_id = Some(web);
        assert!(!apply(&mut s, &without("n1")));
    }

    #[test]
    fn connecting_does_not_count_as_an_edit() {
        let mut s = synced_store();
        edit(&mut s, "n1", |c| c.last_connected = Some(1));
        assert!(!by_node(&mut s, "n1").tailscale.as_ref().unwrap().edited);
    }

    #[test]
    fn another_or_unloaded_tailnet_removes_nothing() {
        let mut s = synced_store();
        let mut other = without("n1");
        other.network.suffix = "tail2.ts.net".into();
        other.devices.clear();
        assert!(!apply(&mut s, &other));

        let empty = r#"{"BackendState": "Running", "MagicDNSSuffix": "tail1.ts.net", "Peer": null}"#;
        assert!(!apply(&mut s, &Tailnet::from(serde_json::from_str::<Status>(empty).unwrap())));
        assert_eq!(s.connections.len(), 2);
    }

    #[test]
    fn a_device_the_user_took_out_stays_out() {
        let mut s = synced_store();
        let gone = by_node(&mut s, "n1").clone();
        s.connections.retain(|c| c.id != gone.id);
        ignore_device(&mut s, &gone);

        assert!(!apply(&mut s, &tailnet()));
        assert_eq!(labels(&s), ["desk"]);
    }

    fn tag_group(s: &mut AppStore, tag: &str) {
        s.groups[0].tailscale_tags = vec![tag.into()];
    }

    #[test]
    fn a_tagged_group_gets_only_devices_with_the_tag() {
        let mut s = store();
        tag_group(&mut s, "tag:server"); // desk has it, web has no tags
        assert!(apply(&mut s, &tailnet()));
        assert_eq!(labels(&s), ["desk"]);
    }

    #[test]
    fn adding_a_tag_removes_only_untouched_connections() {
        let mut s = synced_store();
        tag_group(&mut s, "tag:server");
        assert!(apply(&mut s, &tailnet()));
        assert_eq!(labels(&s), ["desk"]);
        assert!(!apply(&mut s, &tailnet()));

        let mut s = synced_store();
        edit(&mut s, "n1", |c| c.startup_commands = Some("htop".into()));
        tag_group(&mut s, "tag:server");
        assert!(!apply(&mut s, &tailnet()));
    }

    /// Another network whose nodes have the same IDs, as any two Headscale ones do.
    fn elsewhere() -> Tailnet {
        let mut t = tailnet();
        t.network.suffix = "shop.internal".into();
        for d in &mut t.devices {
            d.name = format!("shop-{}", d.name);
            d.ips = vec![format!("100.64.9.{}", d.id.trim_start_matches('n'))];
        }
        t
    }

    fn snapshot(s: &AppStore) -> serde_json::Value {
        serde_json::to_value(s).unwrap()
    }

    #[test]
    fn a_group_ignores_every_network_but_its_own() {
        let mut s = synced_store();
        let before = snapshot(&s);
        assert!(!apply(&mut s, &elsewhere()));
        assert_eq!(snapshot(&s), before);
    }

    #[test]
    fn each_group_gets_its_own_networks_devices() {
        let mut s = synced_store();
        s.groups.push(Group { id: "shop".into(), tailscale_network: None, ..s.groups[0].clone() });
        assert!(apply(&mut s, &elsewhere()));
        assert_eq!(labels(&s), ["desk", "web", "shop-desk", "shop-web"]);

        assert!(!apply(&mut s, &tailnet()));
        assert!(!apply(&mut s, &elsewhere()));
    }

    #[test]
    fn a_group_synced_by_an_older_version_follows_the_network_it_is_linked_to() {
        for now in [tailnet(), elsewhere()] {
            let mut s = synced_store();
            let before = snapshot(&s);
            s.groups[0].tailscale_network = None;
            assert!(apply(&mut s, &now));
            assert_eq!(snapshot(&s), before);
        }
    }

    #[test]
    fn a_renamed_network_is_still_the_same_one() {
        let mut named = tailnet();
        named.network.id = "T1".into();
        let mut s = store();
        apply(&mut s, &named);

        named.network.suffix = "yak-bebop.ts.net".into();
        assert!(apply(&mut s, &named));
        assert_eq!(labels(&s), ["desk", "web"]);
        assert!(s.connections.iter().all(|c| c.tailscale.as_ref().unwrap().tailnet == "yak-bebop.ts.net"));
        assert!(!apply(&mut s, &named));
    }

    fn link(node_id: &str) -> TailscaleLink {
        TailscaleLink { node_id: node_id.into(), tailnet: "tail1.ts.net".into(), synced: None, edited: false }
    }

    #[test]
    fn says_why_a_device_cannot_be_reached() {
        let now = "2026-12-20T12:00:00Z".parse().unwrap();
        let reason = |node: &str, change: &dyn Fn(&mut Status)| {
            let mut status: Status = serde_json::from_str(STATUS).unwrap();
            change(&mut status);
            unreachable_reason(&status, &link(node), now)
        };
        let seen = |at: &'static str| {
            move |s: &mut Status| s.peer.as_mut().unwrap().get_mut("k2").unwrap().last_seen = at.into()
        };

        // Online, so Tailscale is not the problem.
        assert_eq!(reason("n1", &|_| {}), None);
        assert_eq!(reason("gone", &|s| s.peer = None), None);

        for (node, change, expected) in [
            ("n2", &seen("2026-12-14T05:15:14.1Z") as &dyn Fn(&mut Status), "This device is offline in Tailscale, last seen 6 days ago"),
            ("n2", &seen("2026-12-20T10:59:00Z"), "This device is offline in Tailscale, last seen 1 hour ago"),
            ("n2", &seen("0001-01-01T00:00:00Z"), "This device is offline in Tailscale"),
            ("n1", &|s| s.backend_state = "Stopped".into(), "Tailscale is stopped on this computer"),
            ("n1", &|s| s.backend_state = "NeedsLogin".into(), "Tailscale is signed out on this computer"),
            ("n1", &|s| s.magic_dns_suffix = "shop.internal".into(),
                "This device is on the Tailscale network tail1.ts.net, but this computer is on shop.internal"),
            ("gone", &|_| {}, "This device is no longer on the Tailscale network tail1.ts.net"),
        ] {
            assert_eq!(reason(node, change).as_deref(), Some(expected));
        }
    }

    #[test]
    fn tailscale_is_not_blamed_for_other_addresses() {
        for host in ["100.64.0.1", "100.127.0.1", "fd7a:115c:a1e0::1", "web", "WEB.tail1.ts.net."] {
            assert!(is_tailnet_host(host, &link("n1")), "{host}");
        }
        for host in ["192.168.1.10", "100.128.0.1", "fe80::1", "web.lan", "web.tail2.ts.net"] {
            assert!(!is_tailnet_host(host, &link("n1")), "{host}");
        }
    }

    /// A store where the user's own connection to `host` was linked to device n1.
    fn linked_by_name(host: &str) -> AppStore {
        let mut s = synced_store();
        by_node(&mut s, "n1").host = host.into();
        s
    }

    #[test]
    fn a_linked_name_has_the_devices_address() {
        for host in ["web", "WEB", "web.tail1.ts.net"] {
            let address = linked_address(&linked_by_name(host), &tailnet(), host);
            assert_eq!(address.as_deref(), Some("100.64.0.1"), "{host}");
        }
    }

    #[test]
    fn only_linked_connections_in_synced_groups_get_an_address() {
        let mut unlinked = linked_by_name("web");
        by_node(&mut unlinked, "n1").tailscale = None;
        assert_eq!(linked_address(&unlinked, &tailnet(), "web"), None);

        let mut sync_off = linked_by_name("web");
        sync_off.groups[0].tailscale_sync = false;
        assert_eq!(linked_address(&sync_off, &tailnet(), "web"), None);
    }

    #[test]
    fn a_login_is_never_redirected_to_another_machine() {
        // The user pointed the connection somewhere else after it was linked.
        let moved = linked_by_name("web.example.com");
        assert_eq!(linked_address(&moved, &tailnet(), "web.example.com"), None);

        // Same name and node ID on another tailnet.
        let mut other = tailnet();
        other.network.suffix = "tail2.ts.net".into();
        assert_eq!(linked_address(&linked_by_name("web"), &other, "web"), None);
    }
}
