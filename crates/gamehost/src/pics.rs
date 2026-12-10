//! A running game's app info as a KeyValues tree, for the fields steamcli's
//! `AppInfo` leaves out (controller configurations).

use crate::AppId;
use net::Connection;

/// The `appinfo` object of one app's info, or `None` when Steam sends none.
pub async fn raw_app_info(conn: &Connection, app_id: AppId) -> Option<vdf::Obj> {
    let text = steamcli_core::library::app_info_text(conn, app_id)
        .await
        .ok()??;
    vdf::parse(text.trim_end_matches('\0'))
        .ok()?
        .obj("appinfo")
        .cloned()
}
