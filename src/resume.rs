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
