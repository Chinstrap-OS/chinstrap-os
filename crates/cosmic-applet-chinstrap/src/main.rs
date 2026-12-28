//! Native COSMIC panel applet for monitoring Chinstrap OS sandboxes and approvals.

mod app;
mod client;

use tracing_subscriber::EnvFilter;

fn main() -> cosmic::iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    cosmic::applet::run::<app::ChinstrapApplet>(())
}
