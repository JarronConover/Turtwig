/*! Images in chats, decoded at the size they're shown (not their full size), off the main thread, and
kept up to `chat.image_cache_mb` (the least recently shown go first, out of the GPU too). `image` nodes keep
their full size and have limits of their own: `perf.image_cache_mb`, and `perf.image_idle_s` off screen. */

use crate::workspace::Workspace;
use gpui_kit::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) enum Source {
    Bytes(Arc<[u8]>),
    File(std::path::PathBuf),
}

enum Thumb {
    Loading,
    Failed,
    Ready { image: Arc<RenderImage>, bytes: usize, shown: u64 },
}

#[derive(Default)]
pub(crate) struct Thumbs {
    by_key: HashMap<String, Thumb>,
    bytes: usize,
    /** The images each region (or "" the window) showed when it last drew: on screen, so never let go. */
    shown_by: HashMap<String, HashSet<String>>,
}

impl Thumbs {
    /** `owner` draws again: what it shows is noted afresh. */
    pub fn clear(&mut self, owner: &str) {
        self.shown_by.remove(owner);
        NODES.with(|n| n.borrow_mut().shown_by.remove(owner));
    }

    /** Regions gone from the window no longer show anything. */
    pub fn keep(&mut self, live: &HashSet<String>) {
        self.shown_by.retain(|owner, _| owner.is_empty() || live.contains(owner));
        NODES.with(|n| n.borrow_mut().shown_by.retain(|owner, _| owner.is_empty() || live.contains(owner)));
    }

    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    pub fn kb(&self) -> usize {
        self.bytes / 1024
    }
}

/** `bytes` decoded and scaled down to fit `max` pixels, as BGRA (what GPUI draws). */
fn decode(bytes: &[u8], max: (u32, u32)) -> Option<RenderImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > max.0 || img.height() > max.1 { img.thumbnail(max.0, max.1) } else { img };
    let mut rgba = img.into_rgba8();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    Some(RenderImage::new(smallvec::SmallVec::from_elem(image::Frame::new(rgba), 1)))
}

/** What `image` nodes (and backgrounds) loaded, kept by GPUI's asset cache until it's told to let go. */
#[derive(Default)]
struct Nodes {
    loaded: HashMap<Resource, Loaded>,
    /** As `Thumbs::shown_by`. */
    shown_by: HashMap<String, HashSet<Resource>>,
    bytes: usize,
    /** Counts images drawn: a bigger `shown` is more recent. */
    tick: u64,
    let_go: u64,
    /** When `idle` last looked. */
    looked: Option<Instant>,
}

/** A picture to let go of: None when it went by before it was decoded (GPUI holds what came of it all the same). */
type LetGo = (Resource, Option<Arc<RenderImage>>);

struct Loaded {
    /** None until it's decoded, or when it couldn't be. */
    image: Option<Arc<RenderImage>>,
    bytes: usize,
    shown: u64,
    /** When a look first found it off screen; None while it's on. */
    left: Option<Instant>,
}

thread_local! {
    static NODES: RefCell<Nodes> = RefCell::new(Nodes::default());
}

impl Nodes {
    fn showing(&mut self, owner: String, source: &Resource) {
        self.tick += 1;
        self.loaded.entry(source.clone()).or_insert(Loaded { image: None, bytes: 0, shown: 0, left: None }).shown = self.tick;
        self.shown_by.entry(owner).or_default().insert(source.clone());
    }

    fn decoded(&mut self, source: &Resource, image: &Arc<RenderImage>) {
        let Some(l) = self.loaded.get_mut(source).filter(|l| l.image.is_none()) else { return };
        l.image = Some(image.clone());
        l.bytes = (0..image.frame_count()).filter_map(|i| image.as_bytes(i)).map(<[u8]>::len).sum();
        self.bytes += l.bytes;
    }

    /** Takes out the least recently shown past `budget` bytes, never one on screen. */
    fn over(&mut self, budget: usize) -> Vec<LetGo> {
        if self.bytes <= budget {
            return vec![];
        }
        let on_screen: HashSet<&Resource> = self.shown_by.values().flatten().collect();
        let mut old: Vec<(u64, Resource)> = self.loaded.iter().filter(|(k, l)| l.image.is_some() && !on_screen.contains(k)).map(|(k, l)| (l.shown, k.clone())).collect();
        old.sort_by_key(|(shown, _)| *shown);
        let mut out = vec![];
        for (_, source) in old {
            if self.bytes <= budget {
                break;
            }
            out.extend(self.take(source));
        }
        out
    }

    fn take(&mut self, source: Resource) -> Option<LetGo> {
        let Loaded { image, bytes, .. } = self.loaded.remove(&source)?;
        self.bytes -= bytes;
        self.let_go += 1;
        Some((source, image))
    }

    /** Takes out what has been off screen for `after`. Looks at most once a second: it's asked every frame. */
    fn idle(&mut self, after: Duration, now: Instant) -> Vec<LetGo> {
        if self.looked.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(900)) {
            return vec![];
        }
        self.looked = Some(now);
        let on_screen: HashSet<&Resource> = self.shown_by.values().flatten().collect();
        let mut old = vec![];
        for (source, l) in &mut self.loaded {
            if on_screen.contains(source) {
                l.left = None;
            } else if now.saturating_duration_since(*l.left.get_or_insert(now)) >= after {
                old.push(source.clone());
            }
        }
        old.into_iter().filter_map(|s| self.take(s)).collect()
    }

    /** How long until `idle` has something to do, if nothing more is drawn: the first picture off screen is due, or
    one that just left is to be noted. None when all are on screen. */
    fn next_look(&self, after: Duration, now: Instant) -> Option<Duration> {
        const SOON: Duration = Duration::from_secs(1);
        let on_screen: HashSet<&Resource> = self.shown_by.values().flatten().collect();
        let off = self.loaded.iter().filter(|(s, _)| !on_screen.contains(s));
        off.map(|(_, l)| l.left.map_or(SOON, |t| (t + after).saturating_duration_since(now).max(SOON))).min()
    }
}

/** A picture from a file or URL at its own size, let go (`perf.image_cache_mb`) once it's long off screen. */
pub(crate) fn bounded(source: Resource) -> Img {
    NODES.with(|n| n.borrow_mut().showing(super::region::owner(), &source));
    img(move |window: &mut Window, cx: &mut App| {
        let got = window.use_asset::<ImgResourceLoader>(&source, cx);
        if let Some(Ok(image)) = &got {
            NODES.with(|n| n.borrow_mut().decoded(&source, image));
        }
        got
    })
}

fn trim_nodes(budget: usize, idle: Duration, window: &mut Window, cx: &mut App) {
    let gone = NODES.with(|n| {
        let mut n = n.borrow_mut();
        let mut gone = n.over(budget);
        gone.extend(n.idle(idle, Instant::now()));
        gone
    });
    for (source, image) in gone {
        ImageSource::Resource(source).remove_asset(cx);
        if let Some(image) = image {
            cx.drop_image(image, Some(window));
        }
    }
}

/** For inspect.json: how many `image` node pictures are held, their size, and how many were let go. */
pub(crate) fn nodes_inspect() -> serde_json::Value {
    NODES.with(|n| {
        let n = n.borrow();
        serde_json::json!({"held": n.loaded.values().filter(|l| l.image.is_some()).count(), "kb": n.bytes / 1024, "let_go": n.let_go})
    })
}

impl Workspace {
    /** The image under `key` at `size` points, once decoded (until then None, and the view redraws when it is). */
    pub(crate) fn thumb(&mut self, key: &str, source: impl FnOnce() -> Source, size: (f32, f32), window: &Window, cx: &mut Context<Self>) -> Option<Arc<RenderImage>> {
        let frame = self.render_generation;
        let owner = super::region::owner();
        self.thumbs.shown_by.entry(owner.clone()).or_default().insert(key.to_string());
        match self.thumbs.by_key.get_mut(key) {
            Some(Thumb::Ready { image, shown, .. }) => {
                *shown = frame;
                return Some(image.clone());
            }
            Some(_) => return None,
            None => {}
        }
        self.thumbs.by_key.insert(key.to_string(), Thumb::Loading);
        let scale = window.scale_factor();
        let max = ((size.0 * scale).ceil().max(1.) as u32, (size.1 * scale).ceil().max(1.) as u32);
        let source = source();
        let key = key.to_string();
        cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_spawn(async move {
                    let bytes: Arc<[u8]> = match source {
                        Source::Bytes(b) => b,
                        Source::File(p) => std::fs::read(p).ok()?.into(),
                    };
                    decode(&bytes, max)
                })
                .await;
            let _ = this.update(cx, |ws, cx| {
                let thumb = match decoded {
                    Some(img) => {
                        let bytes = img.as_bytes(0).map_or(0, <[u8]>::len);
                        ws.thumbs.bytes += bytes;
                        Thumb::Ready { image: Arc::new(img), bytes, shown: ws.render_generation }
                    }
                    None => Thumb::Failed,
                };
                ws.thumbs.by_key.insert(key, thumb);
                ws.notify_owner(&owner, cx);
            });
        })
        .detach();
        None
    }

    /** Lets go of `image` node pictures past their limits. An app just closed may draw nothing more, so while any is
    held off screen it looks again by itself. */
    fn trim_image_nodes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let budget = (self.settings.num("perf.image_cache_mb", 96.).max(0.) * 1024. * 1024.) as usize;
        let idle = Duration::from_secs_f64(self.settings.num("perf.image_idle_s", 15.).clamp(1., 86400.));
        trim_nodes(budget, idle, window, cx);
        if self.image_trim.is_some() {
            return;
        }
        if let Some(wait) = NODES.with(|n| n.borrow().next_look(idle, Instant::now())) {
            self.image_trim = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update_in(cx, |ws, window, cx| {
                    ws.image_trim = None;
                    ws.trim_image_nodes(window, cx);
                });
            }));
        }
    }

    /** Lets go of the least recently shown images past `chat.image_cache_mb`, never one on screen. */
    pub(crate) fn trim_thumbs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.trim_image_nodes(window, cx);
        let budget = (self.settings.num("chat.image_cache_mb", 48.) * 1024. * 1024.) as usize;
        if self.thumbs.bytes <= budget {
            return;
        }
        let on_screen: HashSet<&String> = self.thumbs.shown_by.values().flatten().collect();
        let mut ready: Vec<(u64, String)> = self.thumbs.by_key.iter().filter(|(k, _)| !on_screen.contains(k)).filter_map(|(k, t)| match t {
            Thumb::Ready { shown, .. } => Some((*shown, k.clone())),
            _ => None,
        }).collect();
        ready.sort();
        for (_, key) in ready {
            if self.thumbs.bytes <= budget {
                break;
            }
            if let Some(Thumb::Ready { image, bytes, .. }) = self.thumbs.by_key.remove(&key) {
                self.thumbs.bytes -= bytes;
                cx.drop_image(image, Some(window));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // GPUI's glob brings a `test` of its own.
    use std::prelude::v1::test;

    fn picture(px: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::new(smallvec::SmallVec::from_elem(image::Frame::new(image::RgbaImage::new(px, 1)), 1)))
    }

    #[test]
    fn image_nodes_let_go_of_the_oldest_off_screen() {
        let file = |n: usize| Resource::Path(std::path::PathBuf::from(format!("/{n}.png")).into());
        let mut nodes = Nodes::default();
        // A long scroll: each picture (40 bytes) shown once, by one region.
        for n in 0..5 {
            nodes.shown_by.remove("list");
            nodes.showing("list".into(), &file(n));
            nodes.decoded(&file(n), &picture(10));
            nodes.decoded(&file(n), &picture(10));
        }
        nodes.showing("".into(), &file(0));
        assert_eq!(nodes.bytes, 200, "each counts once");
        let gone: Vec<Resource> = nodes.over(100).into_iter().map(|g| g.0).collect();
        // 0 is on screen again, 4 still is.
        assert_eq!(gone, [file(1), file(2), file(3)]);
        assert_eq!(nodes.bytes, 80);
        assert!(nodes.over(0).is_empty(), "never one on screen");
        // Off screen for long enough, even one within the limit goes; one on screen stays however long. The time
        // counts from when it left, not from when anything was last drawn.
        let (keep, t0) = (Duration::from_secs(15), Instant::now());
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(nodes.idle(keep, at(0)).is_empty());
        assert_eq!(nodes.next_look(keep, at(300)), None, "all on screen");
        nodes.shown_by.remove("list");
        assert_eq!(nodes.next_look(keep, at(300)), Some(Duration::from_secs(1)), "one just left");
        assert!(nodes.idle(keep, at(301)).is_empty());
        assert_eq!(nodes.next_look(keep, at(301)), Some(keep));
        let gone: Vec<Resource> = nodes.idle(keep, at(316)).into_iter().map(|g| g.0).collect();
        assert_eq!((gone, nodes.bytes), (vec![file(4)], 40));
        assert_eq!(nodes.next_look(keep, at(316)), None);
        // One scrolled past before it was decoded goes too.
        nodes.showing("list".into(), &file(9));
        nodes.shown_by.remove("list");
        assert!(nodes.idle(keep, at(400)).is_empty());
        let gone = nodes.idle(keep, at(415));
        assert!(gone.len() == 1 && gone[0].0 == file(9) && gone[0].1.is_none());
        // Shown again, it loads and counts again.
        nodes.showing("list".into(), &file(1));
        nodes.decoded(&file(1), &picture(10));
        assert_eq!(nodes.bytes, 80);
    }
}
