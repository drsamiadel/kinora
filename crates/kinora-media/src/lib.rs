//! Media I/O around ffmpeg: decoding, the export pipeline, and the editor's preview player.

pub mod decode;
pub mod export;
pub mod player;
pub mod project;
pub mod audio_preview;
pub mod clicks;
pub mod mix;
pub mod audio_studio;

pub use decode::VideoDecoder;
pub use export::{export, ExportProgress};
pub use player::{Player, PreviewFrame};
pub use project::LoadedProject;
