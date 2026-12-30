use crate::text::pattern;

pattern! {
    GO_FAILED = r"(?m)^FAIL\s+\S+ \[(build|setup) failed\]$";
    GO_ERROR = r"(?m)^\S+\.go:\d+:\d+: .+$";
    CARGO_FAILED = r"(?m)^error: could not compile ";
    CARGO_ERROR = r"(?m)^error(\[E\d+\])?: .+$";
}

/// The first compile error in the output of a command that failed because the code does not build,
/// going by what `go test` and Cargo print then.
pub fn build_error(output: &str) -> Option<&str> {
    [(&GO_FAILED, &GO_ERROR), (&CARGO_FAILED, &CARGO_ERROR)].iter().find_map(|(failed, error)| {
        let found = failed.find(output)?;
        Some(error.find(output).unwrap_or(found).as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_whether_the_code_built() {
        for (output, error) in [
            (
                "# x [x.test]\n./a.go:6:3: undefined: sum\n./a.go:8:2: undefined: sum\nFAIL\tx [build failed]\nFAIL\n",
                Some("./a.go:6:3: undefined: sum"),
            ),
            ("# x\na.go:3:1: syntax error: unexpected }\nFAIL\tx [setup failed]\nFAIL\n", Some("a.go:3:1: syntax error: unexpected }")),
            (
                "   Compiling x v0.1.0 (/x)\nerror[E0425]: cannot find value `sum` in this scope\n --> src/lib.rs:3:9\n\nerror: could not compile `x` (lib test) due to 1 previous error\n",
                Some("error[E0425]: cannot find value `sum` in this scope"),
            ),
            ("--- FAIL: TestAdd (0.00s)\n    a_test.go:7: no\nFAIL\nFAIL\tx\t0.2s\nFAIL\n", None),
            ("test adds ... FAILED\n\nerror: test failed, to rerun pass `--lib`\n", None),
        ] {
            assert_eq!(build_error(output), error, "{output}");
        }
    }
}
