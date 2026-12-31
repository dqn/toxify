/// A command that has GitHub Actions show a message at a line of a file, which is relative to the
/// repository.
pub fn notice(file: &str, line: usize, message: &str) -> String {
    let data = |text: &str| text.replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A");
    let property = |text: &str| data(text).replace(':', "%3A").replace(',', "%2C");
    format!("::notice file={},line={line},title=karaburi::{}\n", property(file), data(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_ends_a_property_or_the_command() {
        assert_eq!(notice("a,b:c.ts", 1, "50%, a:b\nc"), "::notice file=a%2Cb%3Ac.ts,line=1,title=karaburi::50%25, a:b%0Ac\n");
    }
}
