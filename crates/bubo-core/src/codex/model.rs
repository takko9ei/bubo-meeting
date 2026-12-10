/// Reject model names that cannot be passed or shown as a single CLI identifier.
pub(crate) fn model_id(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        }))
    .then_some(value)
}
