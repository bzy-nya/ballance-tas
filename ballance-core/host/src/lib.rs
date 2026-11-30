//! Scene data, sampled input and services exchanged between a game backend and its host.
pub mod action;
pub mod activation;
pub mod assets;
pub mod binding;
pub mod frame;
pub mod host;
pub mod rigid_body;
#[cfg(feature = "runtime-profile")]
pub mod profiling;
pub mod scene;
pub use host::FrameInput;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
