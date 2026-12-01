// SPDX-License-Identifier: GPL-3.0-only

//! Unread count on the app's icon in docks and task bars, through the Unity
//! launcher API (`com.canonical.Unity.LauncherEntry`): a D-Bus signal that
//! Ubuntu's dock, Dash to Dock / Dash to Panel and KDE Plasma show as a
//! badge. COSMIC's dock does not read it yet (pop-os/cosmic-applets#1563);
//! the count appears there once it does.

use std::collections::HashMap;

use zbus::Variant;

use crate::app::APP_ID;

const INTERFACE: &str = "com.canonical.Unity.LauncherEntry";
const PATH: &str = "/io/github/satyakommula96/CosmicMail/LauncherEntry";

/// Shows `count` on the icon, or no badge for zero.
pub async fn set_count(connection: zbus::Connection, count: u32) {
    let app_uri = format!("application://{APP_ID}.desktop");
    let mut properties: HashMap<&str, Variant<'_>> = HashMap::new();
    properties.insert("count", Variant::I64(i64::from(count)));
    properties.insert("count-visible", Variant::Bool(count > 0));
    let result = connection
        .emit_signal(
            None::<&str>,
            PATH,
            INTERFACE,
            "Update",
            &(app_uri.as_str(), properties),
        )
        .await;
    match result {
        Ok(()) => tracing::debug!(count, "launcher badge updated"),
        Err(e) => tracing::debug!("could not update the launcher badge: {e}"),
    }
}
