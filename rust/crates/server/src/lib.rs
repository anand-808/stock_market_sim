//! The desk's HTTP server: the HTTP layer of optionselling/webui.py (`handle_request`, `make_handler`,
//! `BackgroundRunner`, `DeskHTTPServer`, `make_server`, `serve`), with the desk logic behind the
//! [`webui::Desk`] trait.

pub mod assets;
pub mod guest;
pub mod gz;
pub mod hosted;
pub mod http1;
pub mod pyjson_io;
pub mod pystd;
pub mod webui;
pub mod widget;

pub use webui::{
    handle_request, make_server, serve, session_works, BackgroundRunner, Desk, DeskError, DeskHttpServer, DeskResult,
    Payload, ServeOptions, ServerOptions,
};
