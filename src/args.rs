use crate::errors::{Error, Result};

/// An option, and whether it takes a value. `help` is `-h` too.
#[derive(Clone)]
pub struct Spec {
    pub name: &'static str,
    pub takes_value: bool,
}

pub const fn flag(name: &'static str) -> Spec {
    Spec { name, takes_value: false }
}

pub const fn value(name: &'static str) -> Spec {
    Spec { name, takes_value: true }
}

#[derive(Debug, Default)]
pub struct Args {
    /// In the order given, with an empty value for one that takes none.
    pub options: Vec<(&'static str, String)>,
    pub positionals: Vec<String>,
    /// What comes after `--`.
    pub rest: Option<Vec<String>>,
}

impl Args {
    pub fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(option, _)| *option == name)
    }

    /// The last value given.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(option, _)| *option == name).map(|(_, value)| value.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<String> {
        self.options.iter().filter(|(option, _)| *option == name).map(|(_, value)| value.clone()).collect()
    }
}

/// Read arguments the way `parseArgs` of Node does.
pub fn parse(specs: &[Spec], given: &[String]) -> Result<Args> {
    let separator = given.iter().position(|word| word == "--");
    let own = &given[..separator.unwrap_or(given.len())];
    let mut args = Args { rest: separator.map(|at| given[at + 1..].to_vec()), ..Args::default() };
    let mut words = own.iter();
    while let Some(word) = words.next() {
        if !word.starts_with('-') || word == "-" {
            args.positionals.push(word.clone());
            continue;
        }
        let Some(long) = word.strip_prefix("--") else {
            for short in word[1..].chars() {
                if short != 'h' {
                    return Err(unknown(&format!("-{short}")));
                }
                args.options.push(("help", String::new()));
            }
            continue;
        };
        let (name, inline) = match long.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (long, None),
        };
        let Some(spec) = specs.iter().find(|spec| spec.name == name) else {
            return Err(unknown(&format!("--{name}")));
        };
        let value = match (spec.takes_value, inline) {
            (false, None) => String::new(),
            (false, Some(_)) => return Err(Error::Usage(format!("Option '--{name}' does not take an argument"))),
            (true, Some(value)) => value,
            (true, None) => match words.next() {
                None => return Err(Error::Usage(format!("Option '--{name} <value>' argument missing"))),
                Some(value) if value.len() > 1 && value.starts_with('-') => {
                    return Err(Error::Usage(format!(
                        "Option '--{name}' argument is ambiguous.\nDid you forget to specify the option argument for '--{name}'?\nTo specify an option argument starting with a dash use '--{name}=-XYZ'."
                    )));
                }
                Some(value) => value.clone(),
            },
        };
        args.options.push((spec.name, value));
    }
    Ok(args)
}

/// The options that a help text names.
#[cfg(test)]
pub fn options_in(help: &str) -> std::collections::BTreeSet<&str> {
    let words = help.split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    words.filter_map(|word| word.strip_prefix("--")).filter(|name| !name.is_empty()).collect()
}

fn unknown(option: &str) -> Error {
    Error::Usage(format!(
        "Unknown option '{option}'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- \"{option}\""
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: &[Spec] = &[value("log"), value("sub"), flag("json"), flag("help")];

    fn read(words: &[&str]) -> Result<Args> {
        parse(SPECS, &words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn reads_options_in_any_place_up_to_the_separator() {
        let args = read(&["--sub=-a=b", "x", "--json", "--sub", "", "-", "-h", "--", "--log", "--"]).unwrap();
        assert_eq!(args.options, [("sub", "-a=b".into()), ("json", String::new()), ("sub", String::new()), ("help", String::new())]);
        assert_eq!(args.positionals, ["x", "-"]);
        assert_eq!(args.rest.as_deref(), Some(&["--log".to_owned(), "--".to_owned()][..]));
        assert_eq!((args.get("sub"), args.get("log")), (Some(""), None));
    }

    #[test]
    fn says_what_is_wrong_with_an_option() {
        for (words, message) in [
            (&["--nope"][..], "Unknown option '--nope'."),
            (&["-hx"], "Unknown option '-x'."),
            (&["--log"], "Option '--log <value>' argument missing"),
            (&["--log", "-x"], "Option '--log' argument is ambiguous."),
            (&["--json=1"], "Option '--json' does not take an argument"),
        ] {
            let Err(Error::Usage(found)) = read(words) else { panic!("{words:?} is taken") };
            assert!(found.starts_with(message), "{found}");
        }
    }
}
