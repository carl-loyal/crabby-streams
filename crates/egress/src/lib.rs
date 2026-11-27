mod client;
mod limiter;

pub use bytes::Bytes;
pub use client::{Anonymous, Credentialed, Error, PROFILE, Placement, send};
pub use limiter::{RateLimiter, retry_after, send_limited};
pub use wreq::{Method, RequestBuilder, Response, StatusCode, header};

#[cfg(test)]
mod tests;
