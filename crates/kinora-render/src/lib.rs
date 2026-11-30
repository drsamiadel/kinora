//! GPU compositor (wgpu): turns a decoded screen frame + project settings into a styled frame.

mod gpu;
pub mod scene;
pub mod overlay;
pub mod inputfx;
pub mod text;

pub use gpu::Renderer;
pub use text::TextCache;
pub use scene::{build_scene, output_size, CursorAssets, Layer, Scene, SceneInputs};

/// An RGBA8 image.
#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: std::sync::Arc<Vec<u8>>,
}

impl Image {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self { width, height, rgba: std::sync::Arc::new(rgba) }
    }
}
