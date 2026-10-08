//! A catalog actor owns its SQLite connection. Image workers prepare
//! render-image data without accessing GPUI window or application state. Messages carry generations so obsolete
//! search results and viewer loads cannot overwrite newer state.
use crate::{catalog::Catalog, imaging, model::*};
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

pub enum Command {
    Refresh {
        generation: u64,
        query: Query,
    },
    Page {
        generation: u64,
        query: Query,
        page: usize,
    },
    Scan(PathBuf),
    Import(PathBuf),
    Favorite {
        id: String,
        value: bool,
    },
}
pub enum Event {
    Overview(Overview),
    Count {
        generation: u64,
        count: usize,
    },
    Page {
        generation: u64,
        page: usize,
        photos: Vec<Photo>,
    },
    Progress(usize),
    Complete(String),
    Error(String),
    Thumbnail {
        key: String,
        result: Result<imaging::PreparedImage, String>,
    },
    Preview {
        generation: u64,
        result: Result<imaging::PreparedImage, String>,
    },
}

pub struct Service {
    pub commands: mpsc::Sender<Command>,
    pub events: async_channel::Receiver<Event>,
    thumbs: Arc<(Mutex<ThumbQueue>, Condvar)>,
    preview: Arc<(Mutex<PreviewQueue>, Condvar)>,
    preview_generation: Arc<AtomicU64>,
}
struct PreviewQueue {
    pending: Option<(u64, Photo)>,
    shutdown: bool,
}
struct ThumbQueue {
    queue: VecDeque<(String, Photo)>,
    active: HashSet<String>,
    desired: HashSet<String>,
    shutdown: bool,
}

impl Service {
    pub fn start(database: PathBuf, cache: PathBuf) -> Self {
        let (commands, receiver) = mpsc::channel();
        let (sender, events) = async_channel::bounded(64);
        let actor_sender = sender.clone();
        thread::Builder::new()
            .name("luma-catalog".into())
            .spawn(move || {
                let mut catalog = match Catalog::open(&database) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = actor_sender.send_blocking(Event::Error(e.to_string()));
                        return;
                    }
                };
                let send = |event| {
                    let _ = actor_sender.send_blocking(event);
                };
                if let Ok(overview) = catalog.overview() {
                    send(Event::Overview(overview));
                }
                for command in receiver {
                    let result: anyhow::Result<()> = (|| {
                        match command {
                            Command::Refresh { generation, query } => {
                                send(Event::Count {
                                    generation,
                                    count: catalog.count(&query)?,
                                });
                                send(Event::Overview(catalog.overview()?));
                            }
                            Command::Page {
                                generation,
                                query,
                                page,
                            } => send(Event::Page {
                                generation,
                                page,
                                photos: catalog.page(&query, page * PAGE_SIZE, PAGE_SIZE)?,
                            }),
                            Command::Scan(root) => {
                                let (count, skipped) =
                                    catalog.scan(&root, |n| send(Event::Progress(n)))?;
                                send(Event::Complete(format!(
                                    "Indexed {count} photos · {skipped} skipped"
                                )));
                                send(Event::Overview(catalog.overview()?));
                            }
                            Command::Import(path) => {
                                catalog.import_snapshot(&path)?;
                                send(Event::Complete(
                                    "Python catalog copied. Changes here stay in the Rust catalog."
                                        .into(),
                                ));
                                send(Event::Overview(catalog.overview()?));
                            }
                            Command::Favorite { id, value } => {
                                catalog.set_favorite(&id, value)?;
                                send(Event::Overview(catalog.overview()?));
                            }
                        }
                        Ok(())
                    })();
                    if let Err(error) = result {
                        send(Event::Error(format!("{error:#}")));
                    }
                }
            })
            .expect("start catalog worker");
        let thumbs = Arc::new((
            Mutex::new(ThumbQueue {
                queue: VecDeque::new(),
                active: HashSet::new(),
                desired: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let workers = thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        for index in 0..workers {
            let shared = thumbs.clone();
            let cache = cache.clone();
            let sender = sender.clone();
            thread::Builder::new()
                .name(format!("luma-thumbnail-{index}"))
                .spawn(move || {
                    loop {
                        let (key, photo) = {
                            let (lock, ready) = &*shared;
                            let mut state = lock.lock().unwrap();
                            while state.queue.is_empty() && !state.shutdown {
                                state = ready.wait(state).unwrap();
                            }
                            if state.shutdown {
                                break;
                            }
                            let job = state.queue.pop_front().unwrap();
                            state.active.insert(job.0.clone());
                            job
                        };
                        let result = imaging::thumbnail(&photo, &cache)
                            .map(imaging::prepare)
                            .map_err(|e| format!("{e:#}"));
                        let wanted = {
                            let mut state = shared.0.lock().unwrap();
                            let wanted = state.desired.contains(&key);
                            if !wanted {
                                state.active.remove(&key);
                            }
                            wanted
                        };
                        if wanted
                            && sender
                                .send_blocking(Event::Thumbnail { key, result })
                                .is_err()
                        {
                            break;
                        }
                    }
                })
                .expect("start thumbnail worker");
        }
        let preview = Arc::new((
            Mutex::new(PreviewQueue {
                pending: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let preview_rx = preview.clone();
        let preview_generation = Arc::new(AtomicU64::new(0));
        let current = preview_generation.clone();
        thread::Builder::new()
            .name("luma-preview".into())
            .spawn(move || {
                let mut cache =
                    std::collections::HashMap::<String, (imaging::PreparedImage, u64)>::new();
                let mut tick = 0u64;
                loop {
                    let (generation, photo) = {
                        let mut pending = preview_rx.0.lock().unwrap();
                        while pending.pending.is_none() && !pending.shutdown {
                            pending = preview_rx.1.wait(pending).unwrap();
                        }
                        if pending.shutdown {
                            break;
                        }
                        pending.pending.take().unwrap()
                    };
                    if current.load(Ordering::Relaxed) != generation {
                        continue;
                    }
                    tick += 1;
                    let key = imaging::cache_key(&photo);
                    let result = if let Some((image, last)) = cache.get_mut(&key) {
                        *last = tick;
                        Ok(image.clone())
                    } else {
                        let decoded = imaging::preview(&photo.path)
                            .map(imaging::prepare)
                            .map_err(|e| format!("{e:#}"));
                        if let Ok(image) = &decoded {
                            cache.insert(key, (image.clone(), tick));
                        }
                        while cache.values().map(|(p, _)| p.bytes).sum::<usize>()
                            > 128 * 1024 * 1024
                            || cache.len() > 3
                        {
                            let victim = cache
                                .iter()
                                .min_by_key(|(_, (_, last))| last)
                                .map(|(k, _)| k.clone())
                                .unwrap();
                            cache.remove(&victim);
                        }
                        decoded
                    };
                    if current.load(Ordering::Relaxed) == generation
                        && sender
                            .send_blocking(Event::Preview { generation, result })
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("start preview worker");
        Self {
            commands,
            events,
            thumbs,
            preview,
            preview_generation,
        }
    }

    /// Replace queued work with the current viewport. Active decodes finish, but
    /// obsolete results are discarded before reaching the UI.
    pub fn visible_thumbnails(&self, photos: Vec<Photo>, cached: &HashSet<String>) {
        let mut state = self.thumbs.0.lock().unwrap();
        state.desired = photos
            .iter()
            .filter(|p| !p.missing)
            .map(imaging::cache_key)
            .collect();
        state.queue = photos
            .into_iter()
            .filter(|p| !p.missing)
            .map(|p| (imaging::cache_key(&p), p))
            .filter(|(k, _)| !cached.contains(k) && !state.active.contains(k))
            .take(96)
            .collect();
        self.thumbs.1.notify_all();
    }
    pub fn thumbnail_received(&self, key: &str) {
        self.thumbs.0.lock().unwrap().active.remove(key);
    }

    pub fn request_preview(&self, generation: u64, photo: Photo) -> bool {
        self.preview_generation.store(generation, Ordering::Relaxed);
        self.preview.0.lock().unwrap().pending = Some((generation, photo));
        self.preview.1.notify_one();
        true
    }
    pub fn invalidate_preview(&self, generation: u64) {
        self.preview_generation.store(generation, Ordering::Relaxed);
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.events.close();
        self.thumbs.0.lock().unwrap().shutdown = true;
        self.thumbs.1.notify_all();
        self.preview.0.lock().unwrap().shutdown = true;
        self.preview.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    fn wait_for(service: &Service, mut predicate: impl FnMut(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(event) = service.events.try_recv() {
                if predicate(&event) {
                    return event;
                }
            }
            assert!(Instant::now() < deadline, "worker completion timed out");
            thread::sleep(Duration::from_millis(2));
        }
    }
    #[test]
    fn completed_thumbnail_is_not_queued_twice_and_preview_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.jpg");
        image::RgbImage::from_pixel(800, 600, image::Rgb([100, 150, 200]))
            .save(&path)
            .unwrap();
        let photo = Photo {
            id: "worker-test".into(),
            name: "image.jpg".into(),
            path,
            file_size: 1,
            modified_ns: 1,
            width: 800,
            height: 600,
            favorite: false,
            missing: false,
            rating: 0,
        };
        let service = Service::start(
            dir.path().join("library.sqlite3"),
            dir.path().join("thumbs"),
        );
        let key = imaging::cache_key(&photo);
        service.visible_thumbnails(vec![photo.clone()], &HashSet::new());
        let event = wait_for(&service, |event| matches!(event, Event::Thumbnail { .. }));
        assert!(matches!(event, Event::Thumbnail { result: Ok(_), .. }));
        service.visible_thumbnails(vec![photo.clone()], &HashSet::new());
        {
            let state = service.thumbs.0.lock().unwrap();
            assert!(state.active.contains(&key));
            assert!(
                state.queue.is_empty(),
                "completion remains in flight until acknowledged"
            );
        }
        service.thumbnail_received(&key);
        service.visible_thumbnails(vec![photo.clone()], &HashSet::from([key]));
        assert!(service.thumbs.0.lock().unwrap().queue.is_empty());
        service.request_preview(1, photo.clone());
        let Event::Preview {
            result: Ok(first), ..
        } = wait_for(&service, |event| {
            matches!(event, Event::Preview { generation: 1, .. })
        })
        else {
            panic!("preview failed")
        };
        service.invalidate_preview(2);
        service.request_preview(3, photo);
        let Event::Preview {
            result: Ok(second), ..
        } = wait_for(&service, |event| {
            matches!(event, Event::Preview { generation: 3, .. })
        })
        else {
            panic!("cached preview failed")
        };
        assert!(
            Arc::ptr_eq(&first.image, &second.image),
            "reopening uses the decoded preview cache"
        );
    }
}
