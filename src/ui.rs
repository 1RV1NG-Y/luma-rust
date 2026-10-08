use crate::input::TextInput;
use gpui::{
    AnyElement, App, Bounds, Context, CursorStyle, DispatchPhase, Div, ElementId, Entity,
    FocusHandle, Focusable, FontWeight, KeyBinding, ListSizingBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, RenderImage, ResizeEdge,
    ScrollStrategy, ScrollWheelEvent, SharedString, Stateful, Subscription, Task,
    UniformListDecoration, UniformListScrollHandle, WeakEntity, Window, WindowControlArea, actions,
    canvas, div, img, point, prelude::*, px, rgb, uniform_list,
};
use luma_rust::{
    imaging::{self, cache_key},
    model::{Scope, *},
    service::{Command, Event, Service},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

const BG: u32 = 0x191d21;
const SURFACE: u32 = 0x20252a;
const LINE: u32 = 0x30363d;
const TEXT: u32 = 0xe7ecef;
const MUTED: u32 = 0x929da6;
const ACCENT: u32 = 0xe8b98a;
const THUMB_BUDGET: usize = 64 * 1024 * 1024;
const MAX_PAGES: usize = 8;
const TITLEBAR_HEIGHT: f32 = 38.;

actions!(
    luma,
    [
        AddFolder,
        Search,
        CloseViewer,
        NextPhoto,
        PreviousPhoto,
        Favorite,
        ZoomIn,
        ZoomOut,
        FitImage
    ]
);
pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-o", AddFolder, Some("Gallery")),
        KeyBinding::new("ctrl-f", Search, Some("Gallery")),
        KeyBinding::new("escape", CloseViewer, Some("Gallery")),
        KeyBinding::new("right", NextPhoto, Some("Viewer")),
        KeyBinding::new("left", PreviousPhoto, Some("Viewer")),
        KeyBinding::new("f", Favorite, Some("Viewer")),
        KeyBinding::new("+", ZoomIn, Some("Viewer")),
        KeyBinding::new("=", ZoomIn, Some("Viewer")),
        KeyBinding::new("-", ZoomOut, Some("Viewer")),
        KeyBinding::new("0", FitImage, Some("Viewer")),
    ]);
}

struct CachedImage {
    image: Arc<RenderImage>,
    bytes: usize,
    dimensions: (u32, u32),
    touched: u64,
}
struct Viewer {
    index: usize,
    photo: Photo,
    image: Option<Arc<RenderImage>>,
    dimensions: (u32, u32),
    full_preview: bool,
    error: Option<String>,
    zoom: f32,
    pan: Point<Pixels>,
    drag: Option<(Point<Pixels>, Point<Pixels>)>,
}

pub struct Gallery {
    service: Service,
    overview: Overview,
    query: Query,
    title: String,
    count: usize,
    generation: u64,
    pages: HashMap<usize, (Vec<Photo>, u64)>,
    pending_pages: HashSet<usize>,
    thumbnails: HashMap<String, CachedImage>,
    failed: HashMap<String, String>,
    wanted: HashSet<String>,
    clock: u64,
    bytes: usize,
    viewer: Option<Viewer>,
    pending_viewer: Option<usize>,
    preview_generation: u64,
    focus: FocusHandle,
    viewer_focus: FocusHandle,
    focus_viewer: bool,
    search: Entity<TextInput>,
    search_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    scroll: UniformListScrollHandle,
    status: String,
    busy: bool,
}

impl Gallery {
    pub fn new(service: Service, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = service.events.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                // Drain completions together; one notification per batch.
                let mut batch = vec![event];
                while batch.len() < 64 {
                    match events.try_recv() {
                        Ok(event) => batch.push(event),
                        Err(_) => break,
                    }
                }
                if this
                    .update(cx, |this, cx| {
                        for event in batch {
                            this.receive(event, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let search = cx.new(TextInput::new);
        let observe = cx.observe(&search, |this, input, cx| {
            let text = input.read(cx).content.to_string();
            if this.query.search == text {
                return;
            }
            this.query.search = text;
            this.search_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let _ = this.update(cx, |this, cx| this.refresh(cx));
            }));
        });
        let bounds_observer = cx.observe_window_bounds(window, |_, _, cx| cx.notify());
        let focus = cx.focus_handle();
        window.focus(&focus);
        let mut this = Self {
            service,
            overview: Overview::default(),
            query: Query::default(),
            title: "All photos".into(),
            count: 0,
            generation: 0,
            pages: HashMap::new(),
            pending_pages: HashSet::new(),
            thumbnails: HashMap::new(),
            failed: HashMap::new(),
            wanted: HashSet::new(),
            clock: 0,
            bytes: 0,
            viewer: None,
            pending_viewer: None,
            preview_generation: 0,
            focus,
            viewer_focus: cx.focus_handle(),
            focus_viewer: false,
            search,
            search_task: None,
            _subscriptions: vec![observe, bounds_observer],
            scroll: UniformListScrollHandle::new(),
            status: "Ready · originals stay on disk.".into(),
            busy: false,
        };
        this.refresh(cx);
        this
    }

    fn send(&mut self, command: Command) {
        if self.service.commands.send(command).is_err() {
            self.status = "Catalog worker stopped. Restart Luma to retry.".into();
        }
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.pages.clear();
        self.pending_pages.clear();
        self.pending_viewer = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.send(Command::Refresh {
            generation: self.generation,
            query: self.query.clone(),
        });
        cx.notify();
    }
    fn set_scope(
        &mut self,
        scope: Scope,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.query.scope = scope;
        self.title = title;
        self.close_viewer(window, cx);
        self.refresh(cx);
    }
    fn request_page(&mut self, page: usize) {
        if self.pages.contains_key(&page) || !self.pending_pages.insert(page) {
            return;
        }
        self.send(Command::Page {
            generation: self.generation,
            query: self.query.clone(),
            page,
        });
    }
    fn photo(&mut self, index: usize) -> Option<Photo> {
        let page = index / PAGE_SIZE;
        self.clock += 1;
        if let Some((photos, touched)) = self.pages.get_mut(&page) {
            *touched = self.clock;
            return photos.get(index % PAGE_SIZE).cloned();
        }
        self.request_page(page);
        None
    }
    fn receive(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Overview(overview) => self.overview = overview,
            Event::Count { generation, count } if generation == self.generation => {
                self.count = count;
                self.request_page(0);
            }
            Event::Page {
                generation,
                page,
                photos,
            } if generation == self.generation => {
                self.pending_pages.remove(&page);
                self.clock += 1;
                self.pages.insert(page, (photos, self.clock));
                while self.pages.len() > MAX_PAGES {
                    let victim = *self.pages.iter().min_by_key(|(_, (_, t))| *t).unwrap().0;
                    self.pages.remove(&victim);
                }
                if let Some(index) = self.pending_viewer {
                    if index / PAGE_SIZE == page {
                        self.open_photo(index, cx);
                    }
                }
            }
            Event::Progress(count) => {
                self.busy = true;
                self.status = format!("Indexing… {count} photos found");
            }
            Event::Complete(message) => {
                self.busy = false;
                self.status = message;
                self.refresh(cx);
            }
            Event::Error(message) => {
                self.busy = false;
                self.status = message;
            }
            Event::Thumbnail { key, result } => {
                self.service.thumbnail_received(&key);
                if self.wanted.contains(&key) {
                    match result {
                        Ok(pixels) => {
                            let bytes = pixels.bytes;
                            self.clock += 1;
                            let dimensions = pixels.dimensions;
                            let image = pixels.image;
                            if let Some(previous) = self.thumbnails.insert(
                                key,
                                CachedImage {
                                    image,
                                    bytes,
                                    dimensions,
                                    touched: self.clock,
                                },
                            ) {
                                self.bytes -= previous.bytes;
                                cx.drop_image(previous.image, None);
                            }
                            self.bytes += bytes;
                            while self.bytes > THUMB_BUDGET || self.thumbnails.len() > 192 {
                                let victim = self
                                    .thumbnails
                                    .iter()
                                    .filter(|(k, _)| !self.wanted.contains(*k))
                                    .min_by_key(|(_, v)| v.touched)
                                    .or_else(|| {
                                        self.thumbnails.iter().min_by_key(|(_, v)| v.touched)
                                    })
                                    .map(|(k, _)| k.clone())
                                    .unwrap();
                                let image = self.thumbnails.remove(&victim).unwrap();
                                self.bytes -= image.bytes;
                                cx.drop_image(image.image, None);
                            }
                        }
                        Err(message) => {
                            self.failed.insert(key, message);
                        }
                    }
                }
            }
            Event::Preview { generation, result } if generation == self.preview_generation => {
                if let Some(viewer) = &mut self.viewer {
                    match result {
                        Ok(pixels) => {
                            if viewer.full_preview {
                                if let Some(old) = viewer.image.take() {
                                    cx.drop_image(old, None);
                                }
                            }
                            viewer.dimensions = pixels.dimensions;
                            viewer.image = Some(pixels.image);
                            viewer.full_preview = true;
                            viewer.error = None;
                        }
                        Err(message) => viewer.error = Some(message),
                    }
                }
            }
            _ => {}
        }
    }

    fn pick_folder(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        cx.spawn(async move |this, cx| {
            if let Some(folder) = rfd::AsyncFileDialog::new()
                .set_title("Add a photo folder")
                .pick_folder()
                .await
            {
                let path = folder.path().to_owned();
                let _ = this.update(cx, |this, cx| {
                    this.busy = true;
                    this.status = format!("Scanning {}…", path.display());
                    this.send(Command::Scan(path));
                    cx.notify();
                });
            }
        })
        .detach();
    }
    fn pick_catalog(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        cx.spawn(async move |this, cx| {
            if let Some(file) = rfd::AsyncFileDialog::new()
                .set_title("Copy a Python Luma catalog")
                .add_filter("SQLite catalog", &["sqlite3", "sqlite", "db"])
                .pick_file()
                .await
            {
                let path = file.path().to_owned();
                let _ = this.update(cx, |this, cx| {
                    this.busy = true;
                    this.status = "Copying catalog…".into();
                    this.send(Command::Import(path));
                    cx.notify();
                });
            }
        })
        .detach();
    }
    fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let paths: Vec<_> = self
            .overview
            .libraries
            .iter()
            .filter(|l| match &self.query.scope {
                Scope::Library(id) => l.id == *id,
                _ => true,
            })
            .filter_map(|l| l.path.clone())
            .collect();
        if paths.is_empty() {
            return;
        }
        self.busy = true;
        self.status = "Scanning registered folders…".into();
        for path in paths {
            self.send(Command::Scan(path));
        }
        cx.notify();
    }
    fn open_photo(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.count {
            return;
        }
        self.pending_viewer = Some(index);
        if let Some(photo) = self.photo(index) {
            self.pending_viewer = None;
            if let Some(previous) = self.viewer.take() {
                if previous.full_preview {
                    if let Some(image) = previous.image {
                        cx.drop_image(image, None);
                    }
                }
            }
            let cached = self.thumbnails.get(&cache_key(&photo));
            let image = cached.map(|p| p.image.clone());
            let dimensions = cached.map(|p| p.dimensions).unwrap_or((0, 0));
            self.preview_generation += 1;
            self.service
                .request_preview(self.preview_generation, photo.clone());
            self.wanted.clear();
            self.service.visible_thumbnails(Vec::new(), &HashSet::new());
            self.focus_viewer = true;
            self.viewer = Some(Viewer {
                index,
                photo,
                image,
                dimensions,
                full_preview: false,
                error: None,
                zoom: 1.,
                pan: point(px(0.), px(0.)),
                drag: None,
            });
            cx.notify();
        }
    }
    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(viewer) = self.viewer.take() {
            if viewer.full_preview {
                if let Some(image) = viewer.image {
                    cx.drop_image(image, Some(window));
                }
            }
        }
        self.pending_viewer = None;
        self.preview_generation += 1;
        self.service.invalidate_preview(self.preview_generation);
        if self.query.scope == Scope::Favorites {
            self.refresh(cx);
        }
        window.focus(&self.focus);
        cx.notify();
    }
    fn navigate(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(viewer) = &self.viewer {
            let index = viewer.index.saturating_add_signed(delta);
            if index < self.count {
                self.open_photo(index, cx);
            }
        }
    }
    fn favorite(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = &mut self.viewer {
            viewer.photo.favorite = !viewer.photo.favorite;
            let id = viewer.photo.id.clone();
            let value = viewer.photo.favorite;
            for (photos, _) in self.pages.values_mut() {
                for photo in photos {
                    if photo.id == id {
                        photo.favorite = value;
                    }
                }
            }
            self.send(Command::Favorite { id, value });
            cx.notify();
        }
    }
    fn zoom(&mut self, multiplier: f32, cx: &mut Context<Self>) {
        if let Some(viewer) = &mut self.viewer {
            viewer.zoom = (viewer.zoom * multiplier).clamp(1., 16.);
            if viewer.zoom == 1. {
                viewer.pan = point(px(0.), px(0.));
            }
            cx.notify();
        }
    }
    fn fit(&mut self, cx: &mut Context<Self>) {
        if let Some(viewer) = &mut self.viewer {
            viewer.zoom = 1.;
            viewer.pan = point(px(0.), px(0.));
            cx.notify();
        }
    }

    fn titlebar(&self, window: &Window) -> AnyElement {
        div()
            .id("titlebar")
            .debug_selector(|| "titlebar".into())
            .h(px(TITLEBAR_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .bg(rgb(SURFACE))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .h_full()
                    .flex()
                    .items_center()
                    .px_4()
                    .window_control_area(WindowControlArea::Drag)
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Luma Rust")
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                        } else {
                            window.start_window_move();
                        }
                    })
                    .on_mouse_down(MouseButton::Right, |event, window, _| {
                        window.show_window_menu(event.position)
                    }),
            )
            .child(
                Self::window_button("window-minimize", "−", WindowControlArea::Min)
                    .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                Self::window_button(
                    "window-maximize",
                    if window.is_maximized() { "❐" } else { "□" },
                    WindowControlArea::Max,
                )
                .debug_selector(|| "window-maximize".into())
                .on_click(|_, window, _| window.zoom_window()),
            )
            .child(
                Self::window_button("window-close", "×", WindowControlArea::Close)
                    .on_click(|_, window, _| window.remove_window()),
            )
            .into_any_element()
    }

    fn resize_regions(window: &Window) -> Vec<AnyElement> {
        if window.is_maximized() || window.is_fullscreen() {
            return Vec::new();
        }
        [
            ResizeEdge::Top,
            ResizeEdge::Bottom,
            ResizeEdge::Left,
            ResizeEdge::Right,
            ResizeEdge::TopLeft,
            ResizeEdge::TopRight,
            ResizeEdge::BottomLeft,
            ResizeEdge::BottomRight,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, edge)| {
            let region = div()
                .id(("resize", index))
                .absolute()
                .occlude()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.start_window_resize(edge);
                    cx.stop_propagation();
                });
            match edge {
                ResizeEdge::Top => region
                    .top_0()
                    .left(px(8.))
                    .right(px(8.))
                    .h(px(4.))
                    .cursor(CursorStyle::ResizeUpDown),
                ResizeEdge::Bottom => region
                    .bottom_0()
                    .left(px(8.))
                    .right(px(8.))
                    .h(px(4.))
                    .cursor(CursorStyle::ResizeUpDown),
                ResizeEdge::Left => region
                    .left_0()
                    .top(px(8.))
                    .bottom(px(8.))
                    .w(px(4.))
                    .cursor(CursorStyle::ResizeLeftRight),
                ResizeEdge::Right => region
                    .right_0()
                    .top(px(8.))
                    .bottom(px(8.))
                    .w(px(4.))
                    .cursor(CursorStyle::ResizeLeftRight),
                ResizeEdge::TopLeft => region
                    .top_0()
                    .left_0()
                    .size(px(8.))
                    .cursor(CursorStyle::ResizeUpLeftDownRight),
                ResizeEdge::TopRight => region
                    .top_0()
                    .right_0()
                    .size(px(8.))
                    .cursor(CursorStyle::ResizeUpRightDownLeft),
                ResizeEdge::BottomLeft => region
                    .bottom_0()
                    .left_0()
                    .size(px(8.))
                    .cursor(CursorStyle::ResizeUpRightDownLeft),
                ResizeEdge::BottomRight => region
                    .bottom_0()
                    .right_0()
                    .size(px(8.))
                    .cursor(CursorStyle::ResizeUpLeftDownRight),
            }
            .into_any_element()
        })
        .collect()
    }

    fn window_button(
        id: &'static str,
        label: &'static str,
        area: WindowControlArea,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .w(px(44.))
            .h_full()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .window_control_area(area)
            .cursor_pointer()
            .text_lg()
            .text_color(rgb(TEXT))
            .hover(move |s| {
                s.bg(rgb(if area == WindowControlArea::Close {
                    0xa34444
                } else {
                    0x39424b
                }))
            })
            .child(label)
    }

    fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .px_3()
            .py_2()
            .rounded_lg()
            .text_sm()
            .cursor_pointer()
            .bg(rgb(0x2b3239))
            .text_color(rgb(TEXT))
            .hover(|s| s.bg(rgb(0x39424b)))
            .child(label.into())
    }
    fn nav(
        &self,
        id: impl Into<ElementId>,
        label: String,
        count: usize,
        active: bool,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .px_3()
            .py_2()
            .rounded_lg()
            .cursor_pointer()
            .text_sm()
            .bg(rgb(if active { 0x34302b } else { SURFACE }))
            .text_color(rgb(if active { ACCENT } else { TEXT }))
            .hover(|s| s.bg(rgb(0x30363d)))
            .child(label)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(count.to_string()),
            )
    }
    fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let libraries = self.overview.libraries.clone();
        let albums = self.overview.albums.clone();
        div()
            .w(px(216.))
            .h_full()
            .flex_none()
            .bg(rgb(SURFACE))
            .border_r_1()
            .border_color(rgb(LINE))
            .flex()
            .flex_col()
            .p_4()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .pb_6()
                    .pt_2()
                    .child(
                        div()
                            .size(px(34.))
                            .rounded_lg()
                            .bg(rgb(ACCENT))
                            .text_color(rgb(BG))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xl()
                            .child("L"),
                    )
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Luma"),
                    ),
            )
            .child(
                self.nav(
                    "all",
                    "All photos".into(),
                    self.overview.total,
                    self.query.scope == Scope::All,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.set_scope(Scope::All, "All photos".into(), window, cx)
                })),
            )
            .child(
                self.nav(
                    "favorites",
                    "♡   Favorites".into(),
                    self.overview.favorites,
                    self.query.scope == Scope::Favorites,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.set_scope(Scope::Favorites, "Favorites".into(), window, cx)
                })),
            )
            .child(
                div()
                    .pt_5()
                    .pb_1()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("FOLDERS"),
            )
            .child(
                div()
                    .id("collections")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(libraries.into_iter().map(|collection| {
                        let scope = Scope::Library(collection.id.clone());
                        let active = self.query.scope == scope;
                        let title = collection.name.clone();
                        self.nav(
                            SharedString::from(format!("library-{}", collection.id)),
                            format!("▱   {}", collection.name),
                            collection.count,
                            active,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.set_scope(scope.clone(), title.clone(), window, cx)
                            },
                        ))
                    }))
                    .when(!albums.is_empty(), |s| {
                        s.child(
                            div()
                                .pt_5()
                                .pb_1()
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .child("ALBUMS"),
                        )
                    })
                    .children(albums.into_iter().map(|collection| {
                        let scope = Scope::Album(collection.id.clone());
                        let active = self.query.scope == scope;
                        let title = collection.name.clone();
                        self.nav(
                            SharedString::from(format!("album-{}", collection.id)),
                            format!("□   {}", collection.name),
                            collection.count,
                            active,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.set_scope(scope.clone(), title.clone(), window, cx)
                            },
                        ))
                    })),
            )
            .child(
                Self::button("add-folder", "+  Add folder")
                    .bg(rgb(ACCENT))
                    .text_color(rgb(BG))
                    .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
            )
            .child(
                Self::button("import-catalog", "Copy Python catalog")
                    .text_xs()
                    .on_click(cx.listener(|this, _, _, cx| this.pick_catalog(cx))),
            )
            .child(
                div()
                    .pt_2()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("Originals stay on disk."),
            )
            .into_any_element()
    }

    fn grid(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.count == 0 {
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_4()
                .child(div().text_size(px(46.)).text_color(rgb(ACCENT)).child("▧"))
                .child(div().text_xl().child(if self.overview.total == 0 {
                    "A home for your photos"
                } else {
                    "No matching photos"
                }))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(if self.overview.total == 0 {
                            "Add a folder or copy your Python Luma catalog to get started."
                        } else {
                            "Try another search or collection."
                        }),
                )
                .child(
                    Self::button("empty-add", "Add a folder")
                        .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
                )
                .into_any_element();
        }
        let width = (f32::from(window.viewport_size().width) - 216. - 48.).max(180.);
        let columns = ((width / 230.).floor() as usize).clamp(1, 12);
        let tile_width = (width - 20. * (columns.saturating_sub(1)) as f32) / columns as f32;
        uniform_list(
            "photo-grid",
            self.count.div_ceil(columns),
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                // GPUI also invokes this closure to measure row 0. Keep it pure:
                // only the decoration below knows the actual visible range.
                range
                    .map(|row| {
                        let tiles = (0..columns).filter_map(|column| {
                            let index = row * columns + column;
                            if index >= this.count {
                                return None;
                            }
                            let photo = this
                                .pages
                                .get(&(index / PAGE_SIZE))
                                .and_then(|(photos, _)| photos.get(index % PAGE_SIZE));
                            let mut tile = div()
                                .id(index)
                                .debug_selector(move || format!("photo-{index}"))
                                .w(px(tile_width))
                                .h(px(238.))
                                .flex_none()
                                .flex()
                                .flex_col()
                                .p(px(8.))
                                .gap(px(8.))
                                .overflow_hidden()
                                .cursor_pointer()
                                .rounded_lg()
                                .hover(|s| s.bg(rgb(SURFACE)))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.open_photo(index, cx)),
                                );
                            let key = photo.map(cache_key);
                            let cached = key.as_ref().and_then(|key| this.thumbnails.get(key));
                            let thumb = div()
                                .debug_selector(move || format!("thumbnail-{index}"))
                                .w(px(tile_width - 16.))
                                .h(px(170.))
                                .flex_none()
                                .overflow_hidden()
                                .rounded_lg()
                                .bg(rgb(0x262c32))
                                .when_some(cached, |container, cached| {
                                    container.child(
                                        img(cached.image.clone())
                                            .size_full()
                                            .object_fit(ObjectFit::Cover),
                                    )
                                })
                                .when(cached.is_none(), |container| {
                                    container
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(rgb(MUTED))
                                        .text_xl()
                                        .child(if photo.is_some_and(|p| p.missing) {
                                            "⊘"
                                        } else if key
                                            .as_ref()
                                            .is_some_and(|k| this.failed.contains_key(k))
                                        {
                                            "!"
                                        } else {
                                            "▧"
                                        })
                                });
                            tile = tile.child(thumb);
                            if let Some(photo) = photo {
                                tile = tile
                                    .child(
                                        div()
                                            .h(px(20.))
                                            .flex_none()
                                            .text_sm()
                                            .text_ellipsis()
                                            .child(photo.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .h(px(16.))
                                            .flex_none()
                                            .text_xs()
                                            .text_color(rgb(if photo.favorite {
                                                ACCENT
                                            } else {
                                                MUTED
                                            }))
                                            .child(if photo.missing {
                                                "Original unavailable".into()
                                            } else {
                                                format!(
                                                    "{}{} × {}",
                                                    if photo.favorite { "♥  " } else { "" },
                                                    photo.width,
                                                    photo.height
                                                )
                                            }),
                                    );
                            } else {
                                tile = tile.child(
                                    div().text_xs().text_color(rgb(MUTED)).child("Loading…"),
                                );
                            }
                            Some(tile)
                        });
                        div()
                            .h(px(258.))
                            .w_full()
                            .flex()
                            .items_start()
                            .gap(px(20.))
                            .children(tiles)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .with_sizing_behavior(ListSizingBehavior::Auto)
        .with_decoration(ViewportDecoration {
            gallery: cx.entity().downgrade(),
            columns,
        })
        .track_scroll(self.scroll.clone())
        .w_full()
        .h_full()
        .flex_1()
        .min_h_0()
        .into_any_element()
    }

    fn schedule_visible(&mut self, rows: std::ops::Range<usize>, columns: usize) {
        let mut photos = Vec::new();
        let mut wanted = HashSet::new();
        for index in rows.start * columns..(rows.end * columns).min(self.count) {
            if let Some(photo) = self.photo(index) {
                let key = cache_key(&photo);
                if let Some(cached) = self.thumbnails.get_mut(&key) {
                    cached.touched = self.clock;
                }
                wanted.insert(key);
                photos.push(photo);
            }
        }
        self.wanted = wanted;
        self.failed.retain(|key, _| self.wanted.contains(key));
        let cached = self
            .thumbnails
            .keys()
            .chain(self.failed.keys())
            .cloned()
            .collect();
        self.service.visible_thumbnails(photos, &cached);
    }

    fn viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let viewport = window.viewport_size();
        let viewer = self.viewer.as_ref().unwrap();
        let photo = viewer.photo.clone();
        let area_width = (f32::from(viewport.width) - 288.).max(100.);
        let area_height = (f32::from(viewport.height) - TITLEBAR_HEIGHT - 112.).max(100.);
        let (iw, ih) = viewer.dimensions;
        let fit = (area_width / (iw.max(1) as f32)).min(area_height / (ih.max(1) as f32));
        let fit = if viewer.full_preview {
            fit.min(1.)
        } else {
            fit
        };
        let draw_w = iw as f32 * fit * viewer.zoom;
        let draw_h = ih as f32 * fit * viewer.zoom;
        let max_x = ((draw_w - area_width) / 2.).max(0.);
        let max_y = ((draw_h - area_height) / 2.).max(0.);
        let left = (area_width - draw_w) / 2. + f32::from(viewer.pan.x).clamp(-max_x, max_x);
        let top = (area_height - draw_h) / 2. + f32::from(viewer.pan.y).clamp(-max_y, max_y);
        let canvas = div()
            .id("viewer-canvas")
            .debug_selector(|| "viewer-canvas".into())
            .relative()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x111417))
            .cursor(if viewer.zoom > 1. {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::Arrow
            })
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(20.));
                if delta.y == px(0.) {
                    return;
                }
                this.zoom(if delta.y > px(0.) { 1.12 } else { 1. / 1.12 }, cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if let Some(viewer) = &mut this.viewer {
                        viewer.drag = Some((event.position, viewer.pan));
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some(viewer) = &mut this.viewer {
                    if let Some((origin, pan)) = viewer.drag {
                        viewer.pan = pan + (event.position - origin);
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(v) = &mut this.viewer {
                        v.drag = None;
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if let Some(v) = &mut this.viewer {
                        v.drag = None;
                    }
                    cx.notify();
                }),
            )
            .when_some(viewer.image.clone(), |canvas, image| {
                canvas.child(
                    img(image)
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(draw_w))
                        .h(px(draw_h))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(viewer.image.is_none(), |canvas| {
                canvas.child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(rgb(MUTED))
                        .child(
                            viewer
                                .error
                                .clone()
                                .unwrap_or_else(|| "Loading image…".into()),
                        ),
                )
            });
        div().absolute().inset_0().bg(rgb(BG)).occlude().track_focus(&self.viewer_focus).key_context("Viewer").flex().flex_col()
            .child(div().h(px(64.)).flex_none().flex().items_center().justify_between().px_5().border_b_1().border_color(rgb(LINE))
                .child(div().flex().items_center().gap_4().child(Self::button("back","←  Library").debug_selector(||"viewer-back".into()).on_click(cx.listener(|this,_,window,cx|this.close_viewer(window,cx)))).child(div().text_sm().text_ellipsis().child(photo.name.clone())))
                .child(div().flex().gap_2().child(Self::button("previous","←").on_click(cx.listener(|this,_,_,cx|this.navigate(-1,cx)))).child(Self::button("next","→").on_click(cx.listener(|this,_,_,cx|this.navigate(1,cx)))).child(Self::button("favorite",if photo.favorite{"♥  Favorited"}else{"♡  Favorite"}).text_color(rgb(ACCENT)).on_click(cx.listener(|this,_,_,cx|this.favorite(cx))))))
            .child(div().flex().flex_1().min_h_0().child(canvas).child(div().w(px(288.)).flex_none().p_6().bg(rgb(SURFACE)).flex().flex_col().gap_5()
                .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Photo information"))
                .child(Self::detail("Dimensions",format!("{} × {}",photo.width,photo.height)))
                .child(Self::detail("File size",format!("{:.1} MB",photo.file_size as f64/1_000_000.)))
                .child(Self::detail("Rating",if photo.rating==0{"Unrated".into()}else{"★".repeat(photo.rating as usize)}))
                .child(Self::detail("Location",photo.path.display().to_string()))
                .child(div().pt_4().text_xs().text_color(rgb(MUTED)).child("Scroll to zoom · drag to pan\n← → navigate · F favorite\n0 fit · Esc return"))
                .when(photo.missing,|s|s.child(div().text_sm().text_color(rgb(ACCENT)).child("This original is currently unavailable.")))))
            .child(div().h(px(48.)).flex_none().px_5().flex().items_center().justify_between().border_t_1().border_color(rgb(LINE)).text_xs().text_color(rgb(MUTED))
                .child(format!("{} of {}",viewer.index+1,self.count))
                .child(div().flex().items_center().gap_2().child(Self::button("zoom-out","−").on_click(cx.listener(|this,_,_,cx|this.zoom(1./1.25,cx)))).child(format!("{:.0}% of fit",viewer.zoom*100.)).child(Self::button("zoom-in","+").on_click(cx.listener(|this,_,_,cx|this.zoom(1.25,cx)))).child(Self::button("fit","Fit").on_click(cx.listener(|this,_,_,cx|this.fit(cx)))))
                .child(format!("Preview up to {} px",imaging::PREVIEW_EDGE)))
            .into_any_element()
    }
    fn detail(label: &str, value: String) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child(label.to_string()),
            )
            .child(div().text_sm().child(value))
            .into_any_element()
    }
}

struct ViewportDecoration {
    gallery: WeakEntity<Gallery>,
    columns: usize,
}
impl UniformListDecoration for ViewportDecoration {
    fn compute(
        &self,
        visible_range: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _scroll_offset: Point<Pixels>,
        item_height: Pixels,
        item_count: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        // Route wheel input using the viewport laid out in this frame. This avoids
        // retaining an old list hitbox/extent across compositor maximize changes.
        let gallery = self.gallery.clone();
        let line_height = window.line_height();
        let event_router = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || !bounds.contains(&event.position) {
                        return;
                    }
                    let delta = event.delta.pixel_delta(line_height);
                    let delta_y = if delta.y != px(0.) { delta.y } else { delta.x };
                    if delta_y == px(0.) {
                        return;
                    }
                    let _ = gallery.update(cx, |g, cx| {
                        if g.viewer.is_some() {
                            return;
                        }
                        let handle = g.scroll.0.borrow().base_handle.clone();
                        let offset = handle.offset();
                        let extent = (item_height * item_count - bounds.size.height).max(px(0.));
                        let y = (offset.y + delta_y).clamp(-extent, px(0.));
                        if y != offset.y {
                            handle.set_offset(point(px(0.), y));
                            cx.notify();
                        }
                        // UniformList also installs a bubble handler; consume exactly once.
                        cx.stop_propagation();
                    });
                });
            },
        )
        .size(px(0.));
        let gallery = self.gallery.clone();
        let columns = self.columns;
        window.defer(cx, move |_, cx| {
            let _ = gallery.update(cx, |g, _| g.schedule_visible(visible_range, columns));
        });
        event_router.into_any_element()
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_viewer {
            window.focus(&self.viewer_focus);
            self.focus_viewer = false;
        }
        let sidebar = self.sidebar(cx);
        let grid = self.grid(window, cx);
        let viewer = if self.viewer.is_some() {
            Some(self.viewer(window, cx))
        } else {
            None
        };
        let titlebar = self.titlebar(window);
        let content = div()
            .id("luma")
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .font_family("Cantarell")
            .text_sm()
            .track_focus(&self.focus)
            .key_context("Gallery")
            .on_action(cx.listener(|this, _: &AddFolder, window, cx| this.pick_folder(window, cx)))
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if this.viewer.is_some() {
                    this.close_viewer(window, cx);
                }
                window.focus(&this.search.focus_handle(cx))
            }))
            .on_action(
                cx.listener(|this, _: &CloseViewer, window, cx| this.close_viewer(window, cx)),
            )
            .on_action(cx.listener(|this, _: &NextPhoto, _, cx| this.navigate(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousPhoto, _, cx| this.navigate(-1, cx)))
            .on_action(cx.listener(|this, _: &Favorite, _, cx| this.favorite(cx)))
            .on_action(cx.listener(|this, _: &ZoomIn, _, cx| this.zoom(1.25, cx)))
            .on_action(cx.listener(|this, _: &ZoomOut, _, cx| this.zoom(1. / 1.25, cx)))
            .on_action(cx.listener(|this, _: &FitImage, _, cx| this.fit(cx)))
            .when(self.viewer.is_none(), |root| {
                root.child(
                    div().size_full().flex().child(sidebar).child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .px_6()
                                    .py_5()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_4()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_size(px(28.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(self.title.clone()),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(rgb(MUTED))
                                                    .child(format!("{} photos", self.count)),
                                            ),
                                    )
                                    .child(div().w(px(320.)).child(self.search.clone())),
                            )
                            .child(
                                div()
                                    .px_6()
                                    .pb_4()
                                    .flex_none()
                                    .flex()
                                    .justify_between()
                                    .items_center()
                                    .child(div().text_xs().text_color(rgb(MUTED)).child(
                                        if self.query.search.is_empty() {
                                            "Your photos, where you left them."
                                        } else {
                                            "Search results"
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .gap_2()
                                            .child(
                                                Self::button(
                                                    "sort",
                                                    match self.query.sort {
                                                        Sort::Newest => "Newest first ↓",
                                                        Sort::Name => "Name A–Z",
                                                        Sort::Oldest => "Oldest first ↑",
                                                    },
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.query.sort = match this.query.sort {
                                                        Sort::Newest => Sort::Name,
                                                        Sort::Name => Sort::Oldest,
                                                        Sort::Oldest => Sort::Newest,
                                                    };
                                                    this.refresh(cx);
                                                })),
                                            )
                                            .child(
                                                Self::button(
                                                    "rescan",
                                                    if self.busy {
                                                        "Scanning…"
                                                    } else {
                                                        "Rescan"
                                                    },
                                                )
                                                .on_click(
                                                    cx.listener(|this, _, _, cx| this.rescan(cx)),
                                                ),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id("grid-viewport")
                                    .debug_selector(|| "grid-viewport".into())
                                    .px_6()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .child(grid),
                            )
                            .child(
                                div()
                                    .h(px(38.))
                                    .flex_none()
                                    .px_6()
                                    .border_t_1()
                                    .border_color(rgb(LINE))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_xs()
                                    .text_color(rgb(MUTED))
                                    .child(div().text_ellipsis().child(self.status.clone()))
                                    .child(format!(
                                        "Thumbnail memory: {:.1} MB",
                                        self.bytes as f64 / 1_048_576.
                                    )),
                            ),
                    ),
                )
            })
            .children(viewer);
        div()
            .id("window-shell")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .font_family("Cantarell")
            .child(titlebar)
            .child(content)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(rgb(LINE)),
            )
            .children(Self::resize_regions(window))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, ScrollDelta, TestAppContext, VisualTestContext, size};
    use luma_rust::catalog::Catalog;

    fn fixture(
        cx: &mut TestAppContext,
    ) -> (tempfile::TempDir, Entity<Gallery>, &mut VisualTestContext) {
        let dir = tempfile::tempdir().unwrap();
        let pictures = dir.path().join("pictures");
        std::fs::create_dir(&pictures).unwrap();
        for index in 0..100 {
            image::RgbImage::from_pixel(80, 60, image::Rgb([100, 150, 200]))
                .save(pictures.join(format!("photo-{index:03}.jpg")))
                .unwrap();
        }
        let database = dir.path().join("library.sqlite3");
        let mut catalog = Catalog::open(&database).unwrap();
        catalog.scan(&pictures, |_| {}).unwrap();
        let photos = catalog.page(&Query::default(), 0, PAGE_SIZE).unwrap();
        let overview = catalog.overview().unwrap();
        cx.update(|cx| {
            bind(cx);
            TextInput::bind(cx);
        });
        let service = Service::start(database, dir.path().join("thumbs"));
        let (gallery, cx) = cx.add_window_view(move |window, cx| Gallery::new(service, window, cx));
        cx.simulate_resize(size(px(1280.), px(840.)));
        gallery.update(cx, |gallery, cx| {
            gallery.overview = overview;
            gallery.count = photos.len();
            gallery.pages.insert(0, (photos, 0));
            cx.notify();
        });
        cx.run_until_parked();
        (dir, gallery, cx)
    }

    #[gpui::test]
    fn grid_scrolls_after_maximize_and_restore(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        gallery.read_with(cx, |g, _| g.service.events.close());
        cx.run_until_parked();
        for (width, height) in [
            (1280., 840.),
            (1920., 1080.),
            (2560., 1440.),
            (3840., 2160.),
            (1280., 840.),
        ] {
            cx.simulate_resize(size(px(width), px(height)));
            cx.run_until_parked();
            let viewport = cx.debug_bounds("grid-viewport").unwrap();
            assert!(
                viewport.bottom() <= px(height - 38.),
                "grid must stay above footer"
            );
            assert!(
                gallery.read_with(cx, |g, _| g.scroll.is_scrollable()),
                "grid remains scrollable at {width}x{height}"
            );
            cx.simulate_event(ScrollWheelEvent {
                position: viewport.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-500.))),
                ..Default::default()
            });
            assert!(
                gallery.read_with(cx, |g, _| g.scroll.0.borrow().base_handle.offset().y)
                    < px(-100.),
                "wheel scroll at {width}x{height}"
            );
        }
    }

    #[gpui::test]
    fn viewer_reopens_after_returning_to_grid(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        let tile = cx.debug_bounds("photo-0").expect("first tile drawn");
        for _ in 0..3 {
            cx.simulate_click(tile.center(), Modifiers::default());
            assert!(
                gallery.read_with(cx, |g, _| g.viewer.is_some()),
                "click opens viewer"
            );
            let back = cx
                .debug_bounds("viewer-back")
                .expect("viewer back control drawn");
            cx.simulate_click(back.center(), Modifiers::default());
            assert!(
                gallery.read_with(cx, |g, _| g.viewer.is_none()),
                "back closes viewer"
            );
            assert!(cx.debug_bounds("photo-0").is_some(), "grid returns");
        }
    }

    #[gpui::test]
    fn loaded_viewer_reopens_immediately_with_thumbnail(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        let photo = gallery.read_with(cx, |g, _| g.pages[&0].0[0].clone());
        let key = cache_key(&photo);
        let thumbnail = imaging::prepare(image::RgbaImage::from_pixel(
            80,
            60,
            image::Rgba([1, 2, 3, 255]),
        ));
        gallery.update(cx, |g, cx| {
            g.wanted.insert(key.clone());
            g.receive(
                Event::Thumbnail {
                    key: key.clone(),
                    result: Ok(thumbnail.clone()),
                },
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        for _ in 0..5 {
            let tile = cx.debug_bounds("photo-0").unwrap();
            cx.simulate_click(tile.center(), Modifiers::default());
            assert!(
                gallery.read_with(cx, |g, _| g.viewer.as_ref().unwrap().image.is_some()),
                "thumbnail appears before preview completion"
            );
            gallery.update(cx, |g, cx| {
                g.receive(
                    Event::Preview {
                        generation: g.preview_generation,
                        result: Ok(imaging::prepare(image::RgbaImage::from_pixel(
                            800,
                            600,
                            image::Rgba([2, 3, 4, 255]),
                        ))),
                    },
                    cx,
                );
                cx.notify();
            });
            cx.run_until_parked();
            assert!(gallery.read_with(cx, |g, _| g.viewer.as_ref().unwrap().full_preview));
            let back = cx.debug_bounds("viewer-back").unwrap();
            cx.simulate_click(back.center(), Modifiers::default());
            assert!(
                gallery.read_with(cx, |g, _| g.thumbnails.contains_key(&key)),
                "return retains thumbnail"
            );
        }
    }

    #[gpui::test]
    fn viewport_scheduling_ignores_measurement_row_after_scrolling(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        let first = cx.debug_bounds("photo-0").unwrap();
        let first_key = gallery.read_with(cx, |g, _| cache_key(&g.pages[&0].0[0]));
        cx.simulate_event(ScrollWheelEvent {
            position: first.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-1800.))),
            ..Default::default()
        });
        assert!(
            gallery.read_with(cx, |g, _| !g.wanted.contains(&first_key)),
            "measurement of first row must not request its thumbnails"
        );
        assert!(gallery.read_with(cx, |g, _| !g.wanted.is_empty()));
        cx.simulate_resize(size(px(900.), px(600.)));
        let bounds = cx.debug_bounds("photo-12");
        let tile = bounds.expect("resized visible tile is drawn");
        assert!(tile.right() <= px(876.), "tile fits resized viewport");
    }

    #[gpui::test]
    fn grid_has_gutters_and_scrolls(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        let first = cx.debug_bounds("photo-0").unwrap();
        let second = cx.debug_bounds("photo-1").unwrap();
        let next_row = cx.debug_bounds("photo-4").unwrap();
        assert!(
            second.left() - first.right() >= px(16.),
            "horizontal gutter"
        );
        assert!(
            next_row.top() - first.bottom() >= px(16.),
            "vertical gutter"
        );
        cx.simulate_event(ScrollWheelEvent {
            position: first.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-500.))),
            ..Default::default()
        });
        let offset = gallery.read_with(cx, |g, _| g.scroll.0.borrow().base_handle.offset());
        assert!(offset.y < px(-200.), "scroll moves grid");
        assert!(gallery.read_with(cx, |g, _| g.viewer.is_none()));
    }

    #[gpui::test]
    fn viewer_returns_to_scrolled_position(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        let first = cx.debug_bounds("photo-0").unwrap();
        cx.simulate_event(ScrollWheelEvent {
            position: first.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-500.))),
            ..Default::default()
        });
        let offset = gallery.read_with(cx, |g, _| g.scroll.0.borrow().base_handle.offset());
        let tile = cx.debug_bounds("photo-8").expect("scrolled tile visible");
        cx.simulate_click(tile.center(), Modifiers::default());
        assert_eq!(
            gallery.read_with(cx, |g, _| g.viewer.as_ref().unwrap().index),
            8
        );
        let back = cx.debug_bounds("viewer-back").unwrap();
        cx.simulate_click(back.center(), Modifiers::default());
        assert_eq!(
            gallery.read_with(cx, |g, _| g.scroll.0.borrow().base_handle.offset()),
            offset,
            "return preserves grid scroll"
        );
        let tile = cx.debug_bounds("photo-8").unwrap();
        cx.simulate_click(tile.center(), Modifiers::default());
        assert!(
            gallery.read_with(cx, |g, _| g.viewer.is_some()),
            "a scrolled tile opens again"
        );
    }

    #[gpui::test]
    fn viewer_wheel_and_keyboard_work(cx: &mut TestAppContext) {
        let (_dir, gallery, cx) = fixture(cx);
        let first = cx.debug_bounds("photo-0").unwrap();
        cx.simulate_click(first.center(), Modifiers::default());
        let canvas = cx.debug_bounds("viewer-canvas").unwrap();
        cx.simulate_event(ScrollWheelEvent {
            position: canvas.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(120.))),
            ..Default::default()
        });
        assert!(
            gallery.read_with(cx, |g, _| g.viewer.as_ref().unwrap().zoom) > 1.,
            "wheel zoom"
        );
        cx.simulate_keystrokes("right");
        assert_eq!(
            gallery.read_with(cx, |g, _| g.viewer.as_ref().unwrap().index),
            1,
            "next photo"
        );
        cx.simulate_keystrokes("escape");
        assert!(
            gallery.read_with(cx, |g, _| g.viewer.is_none()),
            "escape closes viewer"
        );
    }
}
