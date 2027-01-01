use crate::store::{Group, NewGroup, UpdateGroup, new_id};
use super::connections::{load_store, save_store};
use super::tailscale;

#[tauri::command]
pub async fn list_groups(app: tauri::AppHandle) -> std::result::Result<Vec<Group>, String> {
    load_store(&app)
        .map(|s| s.groups)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn add_group(app: tauri::AppHandle, group: NewGroup) -> std::result::Result<Group, String> {
    let mut store = load_store(&app).map_err(|e| e.to_string())?;
    let g = Group {
        id: new_id(),
        name: group.name,
        color: group.color,
        icon: group.icon,
        parent_id: None,
        username: None,
        credential_ref: None,
        auth_type: None,
        private_key_path: None,
        category_id: group.category_id,
        log_sessions: Default::default(),
        tailscale_sync: false,
        tailscale_tags: vec![],
        tailscale_network: None,
        tailscale_ignored: vec![],
    };
    store.groups.push(g.clone());
    save_store(&app, &store).map_err(|e| e.to_string())?;
    Ok(g)
}

#[tauri::command]
pub async fn update_group(app: tauri::AppHandle, group: UpdateGroup) -> std::result::Result<Group, String> {
    let synced = load_store(&app).map_err(|e| e.to_string())?
        .groups.iter().any(|g| g.id == group.id && g.tailscale_sync);
    let starting = group.tailscale_sync && !synced;
    let network = if starting { tailscale::current_network().await } else { None };

    let mut store = load_store(&app).map_err(|e| e.to_string())?;
    let g = store.groups.iter_mut()
        .find(|g| g.id == group.id)
        .ok_or("Group not found")?;
    g.name = group.name;
    g.color = group.color;
    g.icon = group.icon;
    g.username = group.username;
    g.credential_ref = group.credential_ref;
    g.auth_type = group.auth_type;
    g.private_key_path = group.private_key_path;
    g.category_id = group.category_id;
    g.log_sessions = group.log_sessions;
    // Switching the sync on again starts over, removed devices included.
    if starting {
        g.tailscale_ignored.clear();
        g.tailscale_network = network;
    }
    g.tailscale_sync = group.tailscale_sync;
    g.tailscale_tags = group.tailscale_tags;
    let updated = g.clone();
    save_store(&app, &store).map_err(|e| e.to_string())?;
    Ok(updated)
}

#[tauri::command]
pub async fn delete_group(app: tauri::AppHandle, id: String) -> std::result::Result<(), String> {
    let mut store = load_store(&app).map_err(|e| e.to_string())?;
    store.groups.retain(|g| g.id != id);
    for conn in store.connections.iter_mut() {
        if conn.group_id.as_deref() == Some(&id) {
            conn.group_id = None;
        }
    }
    save_store(&app, &store).map_err(|e| e.to_string())?;
    Ok(())
}
