#[cfg(all(feature = "left", feature = "right"))]
compile_error!("left and right must resolve independently");

/// Return the generated message.
///
/// ```
/// assert!(!app::message().is_empty());
/// ```
pub fn message() -> &'static str {
    env!("BUILD_MESSAGE")
}

#[cfg(test)]
mod tests {
    #[test]
    fn generated_message_is_available_to_tests() {
        assert!(!super::message().is_empty());
    }
}
