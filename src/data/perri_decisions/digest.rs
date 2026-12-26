//! `review_digest`: a fixed-length name for exactly the review that is (or
//! would be) posted. The engine records it for every posted review; job 4's
//! device card signs it, and job 6 checks the same vectors
//! (`tests/fixtures/act/perri-review-digest-*.json`).
//!
//! base64url (no padding) of SHA-256 over:
//!
//! ```text
//! nostromo-perri-review/1\n{event}\n{byte_len(body)}:{body}\n{comment_count}\n
//! for each comment in order: {byte_len(path)}:{path}\t{line}\t{side}\t{byte_len(body)}:{body}\n
//! ```
//!
//! A bare approval is `approve`, an empty body and `0` comments. `leave` posts
//! nothing; its bytes are `nostromo-perri-review/1\nnone\n`.

use base64::Engine;
use sha2::{Digest, Sha256};

use super::PostedReview;

const MAGIC: &str = "nostromo-perri-review/1\n";

/// The bytes the digest is taken over; `None` is `leave` (nothing posted).
pub fn digest_bytes(review: Option<&PostedReview>) -> Vec<u8> {
    let mut out = String::from(MAGIC);
    let Some(r) = review else {
        out.push_str("none\n");
        return out.into_bytes();
    };
    out.push_str(r.event.as_str());
    out.push('\n');
    out.push_str(&format!("{}:{}\n", r.body.len(), r.body));
    out.push_str(&format!("{}\n", r.comments.len()));
    for c in &r.comments {
        out.push_str(&format!(
            "{}:{}\t{}\t{}\t{}:{}\n",
            c.path.len(),
            c.path,
            c.line,
            c.side.as_str(),
            c.body.len(),
            c.body
        ));
    }
    out.into_bytes()
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// The digest of a review as it is posted.
pub fn review_digest(review: &PostedReview) -> String {
    encode(&digest_bytes(Some(review)))
}

/// The digest of `leave` (nothing posted).
pub fn leave_digest() -> String {
    encode(&digest_bytes(None))
}
