//! Credentials are supplied directly by configuration; no environment lookup.
pub fn valid(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 8192
        && value.parse::<hyper::header::HeaderValue>().is_ok()
}
