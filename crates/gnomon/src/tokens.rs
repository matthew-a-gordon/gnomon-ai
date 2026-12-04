//! Estimating how many tokens a text takes, and cutting it to a limit.
//!
//! gnomon has no tokenizer, because the endpoints it calls name none. Both
//! the embedder and the reranker keep a text inside the model's limit with
//! the same bytes-per-token estimate.

/// Bytes of UTF-8 that count as one token. English takes four or more, and
/// Chinese, Japanese and Korean about three, so this keeps a document inside
/// its limit in every script, and trims English text early.
pub(crate) const BYTES_PER_TOKEN: usize = 3;

/// The estimate of the tokens `text` takes.
pub(crate) fn tokens(text: &str) -> usize {
    text.len().div_ceil(BYTES_PER_TOKEN)
}

/// `text` cut to at most `bytes` bytes, at a character's end.
pub(crate) fn trimmed(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
