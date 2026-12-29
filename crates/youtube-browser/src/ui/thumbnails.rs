use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use egui::{ColorImage, TextureHandle, TextureOptions};

// 1枚が最大 0.7MB ほど。画面に同時に出るのは100枚に満たない
const MAX_CACHED_TEXTURES: usize = 300;
const MAX_FAILED_CACHE: usize = 512;
const FAILED_RETRY_TTL: Duration = Duration::from_secs(60);
const WORKER_THREADS: usize = 8;

struct LoadedImage {
    url: String,
    image: Option<ColorImage>,
}

struct CachedTexture {
    handle: TextureHandle,
    last_used: u64,
}

pub struct ThumbnailCache {
    textures: HashMap<String, CachedTexture>,
    tick: u64,
    in_flight: HashSet<String>,
    failed: HashMap<String, Instant>,
    req_tx: Sender<String>,
    res_rx: Receiver<LoadedImage>,
}

impl ThumbnailCache {
    pub fn new(ctx: egui::Context) -> Self {
        let (req_tx, req_rx) = channel::<String>();
        let (res_tx, res_rx) = channel::<LoadedImage>();
        let shared_rx = std::sync::Arc::new(std::sync::Mutex::new(req_rx));

        // 1つを共有して、接続を使い回す
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();

        for _ in 0..WORKER_THREADS {
            let client = client.clone();
            let rx = shared_rx.clone();
            let tx = res_tx.clone();
            let egui_ctx = ctx.clone();
            std::thread::spawn(move || {
                loop {
                    let url = {
                        let Ok(guard) = rx.lock() else { break };
                        let Ok(u) = guard.recv() else { break };
                        u
                    };
                    let mut decoded = None;
                    if let Ok(resp) = client.get(&url).send() {
                        if resp.status().is_success() {
                            if let Ok(bytes) = resp.bytes() {
                                if let Ok(img) = image::load_from_memory(&bytes) {
                                    let rgba = img.to_rgba8();
                                    let size = [rgba.width() as usize, rgba.height() as usize];
                                    decoded = Some(ColorImage::from_rgba_unmultiplied(
                                        size,
                                        rgba.as_raw(),
                                    ));
                                }
                            }
                        }
                    }
                    let _ = tx.send(LoadedImage {
                        url,
                        image: decoded,
                    });
                    egui_ctx.request_repaint();
                }
            });
        }

        Self {
            textures: HashMap::new(),
            tick: 0,
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            req_tx,
            res_rx,
        }
    }

    pub fn poll_uploads(&mut self, ctx: &egui::Context) {
        let mut uploaded = 0;
        while let Ok(item) = self.res_rx.try_recv() {
            self.in_flight.remove(&item.url);
            let Some(color_img) = item.image else {
                if self.failed.len() >= MAX_FAILED_CACHE {
                    let now = Instant::now();
                    self.failed
                        .retain(|_, ts| now.saturating_duration_since(*ts) < FAILED_RETRY_TTL);
                    if self.failed.len() >= MAX_FAILED_CACHE {
                        if let Some(oldest) = self
                            .failed
                            .iter()
                            .min_by_key(|(_, ts)| *ts)
                            .map(|(k, _)| k.clone())
                        {
                            self.failed.remove(&oldest);
                        }
                    }
                }
                self.failed.insert(item.url, Instant::now());
                continue;
            };
            self.failed.remove(&item.url);
            let handle = ctx.load_texture(&item.url, color_img, TextureOptions::LINEAR);
            self.tick = self.tick.wrapping_add(1);
            self.textures.insert(
                item.url,
                CachedTexture {
                    handle,
                    last_used: self.tick,
                },
            );
            while self.textures.len() > MAX_CACHED_TEXTURES {
                if let Some(evict) = self
                    .textures
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used)
                    .map(|(k, _)| k.clone())
                {
                    self.textures.remove(&evict);
                } else {
                    break;
                }
            }
            uploaded += 1;
            if uploaded >= 2 {
                ctx.request_repaint();
                break;
            }
        }
    }

    /// チャンネルのアイコンを丸く描く。見えている分だけ読み込み、届くまでは灰色の丸。
    pub fn avatar(&mut self, ui: &mut egui::Ui, url: &str, size: f32) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::click());
        let visible = ui.is_rect_visible(rect);
        if let Some(tex) = self.get_or_request_visible(url, visible) {
            egui::Image::from_texture((tex.id(), rect.size()))
                .corner_radius(size / 2.0)
                .paint_at(ui, rect);
        } else if visible {
            ui.painter()
                .circle_filled(rect.center(), size / 2.0, ui.visuals().widgets.inactive.bg_fill);
        }
        resp
    }

    pub fn get_or_request(&mut self, url: &str) -> Option<&TextureHandle> {
        self.get_or_request_visible(url, true)
    }

    pub fn get_or_request_visible(&mut self, url: &str, visible: bool) -> Option<&TextureHandle> {
        if url.is_empty() {
            return None;
        }
        if let Some(&failed_at) = self.failed.get(url) {
            if failed_at.elapsed() < FAILED_RETRY_TTL {
                return None;
            }
            self.failed.remove(url);
        }
        if self.textures.contains_key(url) {
            self.tick = self.tick.wrapping_add(1);
            if let Some(entry) = self.textures.get_mut(url) {
                entry.last_used = self.tick;
                return Some(&entry.handle);
            }
        }
        if visible && !self.in_flight.contains(url) {
            self.in_flight.insert(url.to_string());
            let _ = self.req_tx.send(url.to_string());
        }
        None
    }
}
