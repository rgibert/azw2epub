//! Error and performance monitoring with Sentry.
//!
//! Nothing is sent unless a DSN is configured, through `SENTRY_DSN` when run
//! or `AZW2EPUB_SENTRY_DSN` when compiled. `--no-sentry` and the environment
//! variables below turn it off regardless, and building with
//! `--no-default-features` leaves it out altogether.
//!
//! Reports say what went wrong and how long each step took. They never hold
//! file names, book titles or text, or the computer's name.

/// Any of these, set to something other than empty or `0`, disables Sentry.
const DISABLE_VARS: [&str; 2] = ["AZW2EPUB_NO_SENTRY", "DO_NOT_TRACK"];

#[cfg_attr(not(feature = "sentry"), allow(dead_code))]
fn disabled_by_env() -> bool {
    DISABLE_VARS.iter().any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty() && v != "0"))
}

/// Drop anything in a message that may quote the book: Rust's own panic
/// messages show the offending text between quotes or backticks.
#[cfg_attr(not(feature = "sentry"), allow(dead_code))]
fn redact(message: &str) -> String {
    match message.find(['`', '"', '\'']) {
        Some(i) => format!("{}[redacted]", &message[..i]),
        None => message.to_string(),
    }
}

#[cfg(feature = "sentry")]
mod imp {
    use sentry::protocol::SpanStatus;

    /// Keeps the client alive; dropping it sends what is still queued.
    pub struct Guard(#[allow(dead_code)] Option<sentry::ClientInitGuard>);

    pub fn init(enabled: bool) -> Guard {
        if !enabled || super::disabled_by_env() {
            return Guard(None);
        }
        let dsn = std::env::var("SENTRY_DSN").ok().or_else(|| option_env!("AZW2EPUB_SENTRY_DSN").map(String::from));
        let Some(dsn) = dsn.filter(|d| !d.trim().is_empty()) else { return Guard(None) };
        if let Err(e) = dsn.trim().parse::<sentry::types::Dsn>() {
            eprintln!("warning: Sentry is disabled: invalid DSN: {e}");
            return Guard(None);
        }
        // The transport uses the process-wide TLS provider, and there is no
        // default one. This only fails if one is already installed. ring is
        // deprecated for its lack of post-quantum key exchange, but aws-lc
        // aborts where getrandom fails (see Cargo.toml).
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let sample_rate = std::env::var("SENTRY_TRACES_SAMPLE_RATE")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|r| (0.0..=1.0).contains(r))
            .unwrap_or(1.0);
        let options = sentry::ClientOptions::new()
            .dsn(dsn.trim())
            .maybe_release(sentry::release_name!())
            .traces_sample_rate(sample_rate)
            .send_default_pii(false)
            // Otherwise this is the computer's host name.
            .server_name("redacted")
            .before_send(|mut event| {
                for e in &mut event.exception.values {
                    e.value = e.value.as_deref().map(super::redact);
                }
                event.message = event.message.as_deref().map(super::redact);
                Some(event)
            });
        Guard(Some(sentry::init(options)))
    }

    /// Times the conversion of one file and the steps within it.
    pub struct Conversion(sentry::Transaction);

    impl Conversion {
        pub fn start() -> Self {
            let tx = sentry::start_transaction(sentry::TransactionContext::new("convert", "convert"));
            sentry::configure_scope(|scope| scope.set_span(Some(tx.clone().into())));
            Conversion(tx)
        }

        pub fn step<T, E>(&self, name: &str, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
            let span = self.0.start_child(name, name);
            let result = f();
            span.set_status(if result.is_ok() { SpanStatus::Ok } else { SpanStatus::InternalError });
            span.finish();
            result
        }

        /// Describe the book, without identifying it.
        pub fn set_book(&self, format: &str, bytes: usize) {
            self.0.set_data("book.format", format.into());
            self.0.set_data("book.bytes", bytes.into());
            sentry::configure_scope(|scope| scope.set_tag("book.format", format));
        }

        /// Finish, reporting `error` if there was one.
        pub fn finish(self, error: Option<&str>) {
            if let Some(message) = error {
                sentry::capture_message(message, sentry::Level::Error);
            }
            self.0.set_status(if error.is_none() { SpanStatus::Ok } else { SpanStatus::InternalError });
            self.0.finish();
            sentry::configure_scope(|scope| scope.clear());
        }
    }
}

#[cfg(not(feature = "sentry"))]
mod imp {
    pub struct Guard;

    pub fn init(_enabled: bool) -> Guard {
        Guard
    }

    pub struct Conversion;

    impl Conversion {
        pub fn start() -> Self {
            Conversion
        }

        pub fn step<T, E>(&self, _name: &str, f: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
            f()
        }

        pub fn set_book(&self, _format: &str, _bytes: usize) {}

        pub fn finish(self, _error: Option<&str>) {}
    }
}

pub use imp::{init, Conversion};

#[cfg(test)]
mod tests {
    #[test]
    fn redacts_quoted_text() {
        assert_eq!(super::redact("byte index 3 is not a char boundary; it is inside 'é' of `Secret`"),
            "byte index 3 is not a char boundary; it is inside [redacted]");
        assert_eq!(super::redact("invalid HUFF record"), "invalid HUFF record");
    }
}
