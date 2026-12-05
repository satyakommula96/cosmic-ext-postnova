// SPDX-License-Identifier: GPL-3.0-only

//! The renderer thread: its job queue, the documents it keeps, and the work it does for each job.

use super::*;

pub(crate) enum Job {
    Render {
        key: u64,
        html: String,
        options: Options,
        reply: oneshot::Sender<Result<Page, String>>,
    },
    PaintMore {
        key: u64,
        generation: u64,
        reply: oneshot::Sender<Result<Strips, String>>,
    },
    LinkAt {
        key: u64,
        x: f32,
        y: f32,
        reply: oneshot::Sender<Option<String>>,
    },
    Select {
        key: u64,
        generation: u64,
        span: Option<((f32, f32), (f32, f32))>,
        reply: oneshot::Sender<Result<Selection, String>>,
    },
}

/// Keys whose jobs are still wanted; `None` until [`Renderer::retain`] is
/// first called, meaning all of them.
pub(crate) type Live = Arc<Mutex<Option<HashSet<u64>>>>;

/// A rendered document, kept for link lookups and further painting.
pub(crate) struct Kept {
    pub(crate) key: u64,
    pub(crate) generation: u64,
    pub(crate) doc: BaseDocument,
    pub(crate) painting: Painting,
}

/// Where painting a page has got to.
pub(crate) struct Painting {
    pub(crate) options: Options,
    pub(crate) scale: f32,
    pub(crate) height: u32,
    /// Top of the next strip to paint (physical pixels).
    pub(crate) next_y: u32,
    /// Pictures that dark mode leaves alone.
    pub(crate) pictures: Vec<(u32, u32, u32, u32)>,
    /// Physical width of strips without wide content.
    pub(crate) pane_width: u32,
    /// Physical rows `[top, bottom)` with content wider than the pane, and
    /// the width they are painted at. Sorted, not overlapping.
    pub(crate) wide: Vec<(u32, u32, u32)>,
    /// Strips painted so far: top, height and width (physical).
    pub(crate) strips: Vec<(u32, u32, u32)>,
    /// Physical rows the text selection covers, to repaint when it changes.
    pub(crate) selected_rows: Option<(u32, u32)>,
}

impl Painting {
    pub(crate) fn more(&self) -> bool {
        self.next_y < self.height
    }
}

/// The next job to run: link lookups first (a click is waiting), then
/// renders (a message is waiting to show), then the rest of long pages.
pub(crate) fn next_job(queue: &mut VecDeque<Job>) -> Option<Job> {
    let position = queue
        .iter()
        .position(|j| matches!(j, Job::LinkAt { .. } | Job::Select { .. }))
        .or_else(|| queue.iter().position(|j| matches!(j, Job::Render { .. })))
        .or(if queue.is_empty() { None } else { Some(0) })?;
    queue.remove(position)
}

pub(crate) fn run(rx: std::sync::mpsc::Receiver<Job>, live: Live) {
    // Remote fetches run here; documents stay on this thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fetch runtime");
    let mut documents: VecDeque<Kept> = VecDeque::new();
    let mut queue: VecDeque<Job> = VecDeque::new();
    // Renders waiting for remote images. They wait here, not on this
    // thread, so other messages and link clicks are served meanwhile.
    let mut waiting: Vec<Waiting> = Vec::new();
    let mut generations = 0u64;
    let is_live = |key: u64| {
        live.lock()
            .map(|l| l.as_ref().is_none_or(|keys| keys.contains(&key)))
            .unwrap_or(true)
    };

    loop {
        // Finish renders whose downloads are done (or took too long).
        let mut i = 0;
        while i < waiting.len() {
            let w = &mut waiting[i];
            w.started.doc.handle_messages();
            let gone = !is_live(w.key);
            if !gone && w.started.waiting() && Instant::now() < w.deadline {
                i += 1;
                continue;
            }
            let w = waiting.swap_remove(i);
            if gone {
                let _ = w.reply.send(Err(CANCELLED.to_owned()));
                continue;
            }
            let finished =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| finish(w.started)))
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            render(&w.html, w.options, runtime.handle(), false)
                        }))
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
            let result = keep(
                &mut documents,
                &mut generations,
                &is_live,
                w.key,
                w.since,
                finished,
            );
            let _ = w.reply.send(result);
        }

        if queue.is_empty() {
            if waiting.is_empty() {
                match rx.recv() {
                    Ok(job) => queue.push_back(job),
                    Err(_) => break,
                }
            } else {
                match rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(job) => queue.push_back(job),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        queue.extend(rx.try_iter());
        let Some(job) = next_job(&mut queue) else {
            continue;
        };
        match job {
            Job::Render {
                key,
                html,
                options,
                reply,
            } => {
                let superseded = queue
                    .iter()
                    .any(|j| matches!(j, Job::Render { key: k, .. } if *k == key));
                if superseded || !is_live(key) {
                    let _ = reply.send(Err(CANCELLED.to_owned()));
                    continue;
                }
                // A new render of a message replaces one still waiting.
                if let Some(i) = waiting.iter().position(|w| w.key == key) {
                    let _ = waiting.swap_remove(i).reply.send(Err(CANCELLED.to_owned()));
                }
                let since = Instant::now();
                let attempt = |expand: bool| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        start(&html, options, runtime.handle(), expand)
                    }))
                };
                // If a render crashes, try once more without expanding scroll
                // areas before giving up on the message.
                let started = attempt(true)
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        attempt(false)
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
                match started {
                    Ok(started) if started.waiting() => waiting.push(Waiting {
                        key,
                        started,
                        deadline: since + REMOTE_WAIT,
                        since,
                        html,
                        options,
                        reply,
                    }),
                    Ok(started) => {
                        let finished =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                finish(started)
                            }))
                            .or_else(|_| {
                                tracing::warn!(
                                    "render crashed; retrying without scroll-area expansion"
                                );
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    render(&html, options, runtime.handle(), false)
                                }))
                            })
                            .map_err(|_| "the renderer crashed on this message".to_string());
                        let result = keep(
                            &mut documents,
                            &mut generations,
                            &is_live,
                            key,
                            since,
                            finished,
                        );
                        let _ = reply.send(result);
                    }
                    Err(e) => {
                        tracing::warn!("render failed: {e}");
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Job::PaintMore {
                key,
                generation,
                reply,
            } => {
                let superseded = queue
                    .iter()
                    .any(|j| matches!(j, Job::Render { key: k, .. } if *k == key));
                let kept = documents.iter_mut().find(|k| k.key == key);
                let result = match kept {
                    _ if superseded || !is_live(key) => Err(CANCELLED.to_owned()),
                    Some(kept) if kept.generation == generation => {
                        let painted =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                paint_strips(&mut kept.doc, &mut kept.painting, STRIPS_PER_JOB)
                            }));
                        match painted {
                            Ok(tiles) => Ok(Strips {
                                tiles,
                                more: kept.painting.more(),
                            }),
                            Err(_) => {
                                documents.retain(|k| k.key != key);
                                Err("the renderer crashed on this message".to_owned())
                            }
                        }
                    }
                    // Rendered again meanwhile.
                    Some(_) => Err(CANCELLED.to_owned()),
                    None => Err(EVICTED.to_owned()),
                };
                let _ = reply.send(result);
            }
            Job::Select {
                key,
                generation,
                span,
                reply,
            } => {
                // Only the latest of selections queued for the page.
                if queue
                    .iter()
                    .any(|j| matches!(j, Job::Select { key: k, .. } if *k == key))
                {
                    let _ = reply.send(Err(CANCELLED.to_owned()));
                    continue;
                }
                let result = match documents.iter_mut().find(|k| k.key == key) {
                    Some(kept) if kept.generation == generation => {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            select(&mut kept.doc, &mut kept.painting, span)
                        }))
                        .map_err(|_| "the renderer crashed on this message".to_owned())
                    }
                    Some(_) => Err(CANCELLED.to_owned()),
                    None => Err(EVICTED.to_owned()),
                };
                let _ = reply.send(result);
            }
            Job::LinkAt { key, x, y, reply } => {
                let link = documents
                    .iter()
                    .find(|k| k.key == key)
                    .and_then(|k| link_at(&k.doc, x, y));
                let _ = reply.send(link);
            }
        }
    }
}

/// A render waiting for its remote images.
pub(crate) struct Waiting {
    pub(crate) key: u64,
    pub(crate) started: Started,
    pub(crate) deadline: Instant,
    pub(crate) since: Instant,
    /// For a retry, should finishing crash.
    pub(crate) html: String,
    pub(crate) options: Options,
    pub(crate) reply: oneshot::Sender<Result<Page, String>>,
}

/// Keeps a finished render's document for painting and link lookups, and
/// returns its page.
pub(crate) fn keep(
    documents: &mut VecDeque<Kept>,
    generations: &mut u64,
    is_live: &dyn Fn(u64) -> bool,
    key: u64,
    since: Instant,
    finished: Result<(BaseDocument, Painting, Page), String>,
) -> Result<Page, String> {
    match finished {
        Ok((doc, painting, mut page)) => {
            *generations += 1;
            page.key = key;
            page.generation = *generations;
            documents.retain(|k| k.key != key);
            documents.push_back(Kept {
                key,
                generation: *generations,
                doc,
                painting,
            });
            evict(documents, is_live);
            tracing::debug!(
                width = page.width,
                height = page.height,
                blocked = page.blocked,
                more = page.more,
                ms = since.elapsed().as_millis() as u64,
                "rendered email"
            );
            Ok(page)
        }
        Err(e) => {
            tracing::warn!("render failed: {e}");
            Err(e)
        }
    }
}

/// Lets go of the oldest documents beyond [`KEEP_DOCUMENTS`], sparing
/// pages still being painted for messages on screen (up to
/// [`MAX_DOCUMENTS`]): evicting one only to render it again would never
/// let it finish.
pub(crate) fn evict(documents: &mut VecDeque<Kept>, is_live: &dyn Fn(u64) -> bool) {
    while documents.len() > KEEP_DOCUMENTS {
        let spare = |k: &Kept| k.painting.more() && is_live(k.key);
        let oldest_done = documents.iter().position(|k| !spare(k));
        match oldest_done {
            Some(index) => {
                documents.remove(index);
            }
            None if documents.len() > MAX_DOCUMENTS => {
                documents.pop_front();
            }
            None => break,
        }
    }
}
