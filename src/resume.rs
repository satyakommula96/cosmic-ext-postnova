// SPDX-License-Identifier: GPL-3.0-only

//! Wake-up from suspend, from logind's `PrepareForSleep(false)` signal on
//! the system bus. Mail that arrived while asleep is fetched right away
//! instead of at the next periodic sync.

use futures::{Stream, StreamExt};

/// Waits this long after waking before syncing: the network usually needs
/// a moment to come back.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// One item per wake-up. Ends (logging why) if logind is unreachable.
pub fn wakeups() -> impl Stream<Item = ()> {
    futures::stream::once(listen()).flatten()
}

async fn listen() -> futures::stream::BoxStream<'static, ()> {
    match subscribe().await {
        Ok(stream) => stream,
        Err(e) => {
            tracing::info!("not watching for wake-up from suspend: {e}");
            futures::stream::empty().boxed()
        }
    }
}

async fn subscribe() -> zbus::Result<futures::stream::BoxStream<'static, ()>> {
    let connection = zbus::Connection::system().await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.login1")
        .interface("org.freedesktop.login1.Manager")
        .member("PrepareForSleep")
        .path("/org/freedesktop/login1")
        .build()?;
    let messages = zbus::MessageStream::for_match_rule(rule, &connection, None).await?;
    tracing::debug!("watching for wake-up from suspend");
    Ok(messages
        .filter_map(|message| async move {
            // `true` when going to sleep, `false` on waking.
            let going_to_sleep: bool = message.ok()?.body().deserialize().ok()?;
            (!going_to_sleep).then_some(())
        })
        .then(|()| async {
            tracing::info!("woke up from suspend; syncing");
            tokio::time::sleep(SETTLE).await;
        })
        .boxed())
}

/// One item each time NetworkManager reports a full connection again
/// (state 70, connected with internet). Ends quietly without NetworkManager.
pub fn network_up() -> impl Stream<Item = ()> {
    futures::stream::once(async {
        match network_events().await {
            Ok(stream) => stream,
            Err(e) => {
                tracing::info!("not watching the network: {e}");
                futures::stream::empty().boxed()
            }
        }
    })
    .flatten()
}

async fn network_events() -> zbus::Result<futures::stream::BoxStream<'static, ()>> {
    const CONNECTED_GLOBAL: u32 = 70;
    let connection = zbus::Connection::system().await?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.NetworkManager")
        .interface("org.freedesktop.NetworkManager")
        .member("StateChanged")
        .build()?;
    let messages = zbus::MessageStream::for_match_rule(rule, &connection, None).await?;
    tracing::debug!("watching the network");
    Ok(messages
        .filter_map(|message| async move {
            let state: u32 = message.ok()?.body().deserialize().ok()?;
            (state == CONNECTED_GLOBAL).then_some(())
        })
        .then(|()| async {
            tracing::info!("network is back; syncing");
            // A moment for DNS and routes to settle.
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        })
        .boxed())
}
