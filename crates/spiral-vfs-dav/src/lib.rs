#![deny(unsafe_code)]

mod auth;
mod backend;
mod client;
mod path;
mod registry;
mod tls;
mod xml;

pub use backend::{DavBackend, DavFactory, DavPrompter, MAX_AUTH_PROMPTS};
pub use client::MAX_REDIRECTS;
pub use tls::{PinnedCert, install_crypto_provider, resolve_redirect, same_origin};
pub use xml::{DAV_NAMESPACE, MAX_PROPFIND_BYTES};
