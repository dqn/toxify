use crate::text::pattern;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FileKind {
    Source,
    Test,
    Support,
    Other,
}

pattern! {
    TEST = r"\.(test|spec)\.[cm]?[jt]sx?$";
    TYPE_TEST = r"\.(test|spec)-d\.[cm]?tsx?$";
    SUPPORT_DIR = r"(^|/)_*(tests?|specs?|mocks?|fixtures?|snapshots?|testdata|e2e|tests?[-_](helpers?|utils?|fixtures?|support))_*/";
    // Helpers and setup files, whatever joins the words of their names: `test-utils`, `testUtils`, `vitest.setup`.
    SUPPORT_FILE = r"(?x)
        (^|/)(?i:
            tests?[-_.]?(helpers?|utils?|fixtures?|support)
            | (tests?|vitest|jest)[-_.]?setup
            | setup[-_.]?(tests?|vitest|jest)
        )\.[cm]?[jt]sx?$";
    // Tests in other languages, which Vitest does not run.
    OTHER_TEST = r"_test\.(go|py|rb)$|_spec\.rb$|(^|/)(test_[^/]*|conftest)\.py$|Tests?\.(java|kt|cs|swift)$";
    OTHER = r"(?x)
        (^|/)\.
        | \.mdx?$
        | (^|/)(package\.json|package-lock\.json|npm-shrinkwrap\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|(yarn|deno)\.lock|bun\.lockb?)$
        | (^|/)((Cargo|Gemfile|Pipfile|composer|flake|poetry|uv)\.lock|go\.sum)$
        | (^|/)tsconfig[^/]*\.json$
        | \.config\.[cm]?[jt]s$";
    DECIDES_CODE = r"(?x)
        (^|/)(package\.json|package-lock\.json|npm-shrinkwrap\.json|pnpm-lock\.yaml|pnpm-workspace\.yaml|(yarn|deno)\.lock|bun\.lockb?)$
        | (^|/)[jt]sconfig[^/]*\.json$
        | (^|/)\.(babel|swc|postcss|browserslist)[^/]*$
        | \.config\.[cm]?[jt]s$";
    FIXTURES = r"(^|/)(_*(tests?[-_])?fixtures?_*|testdata)/";
    // What tools keep for themselves, and what is for people.
    ASIDE = r"(^|/)(\.(agents?|claude|codex|cursor|idea|vscode|turbo|cache)|coverage)/|(^|/)\.(DS_Store|eslintcache)$|\.(tsbuildinfo|log)$";
    DECLARATION = r"\.d(\.[^/.]+)?\.[cm]?ts$";
    MOCKS = r"^(?:.*/)?_*mocks?_*/";
    E2E = r"(^|/)e2e/";
}

/// The innermost directory of mocks that holds the file, up to its slash.
pub fn mocks_dir(name: &str) -> Option<&str> {
    MOCKS.find(name).map(|found| found.as_str())
}

/// Whether a file only declares types for other code.
pub fn is_declaration(name: &str) -> bool {
    DECLARATION.is_match(name)
}

/// Whether a test may act on real services, going by its directory.
pub fn is_e2e(name: &str) -> bool {
    E2E.is_match(name)
}

/// Whether a file decides what tools make of the code in others: a config, or what is installed.
pub fn decides_code(name: &str) -> bool {
    DECIDES_CODE.is_match(name)
}

/// Whether a file is for tests to read.
pub fn is_fixture(name: &str) -> bool {
    FIXTURES.is_match(name)
}

/// Whether no test should go by a file that Git ignores.
pub fn is_aside(name: &str) -> bool {
    ASIDE.is_match(name)
}

/// What a changed file is: only `source` files are reverted, unless an option says otherwise.
pub fn file_kind(name: &str) -> FileKind {
    if OTHER.is_match(name) {
        FileKind::Other
    } else if TEST.is_match(name) {
        FileKind::Test
    } else if [&TYPE_TEST, &OTHER_TEST, &SUPPORT_DIR, &SUPPORT_FILE].iter().any(|pattern| pattern.is_match(name)) {
        FileKind::Support
    } else {
        FileKind::Source
    }
}

#[cfg(test)]
mod tests {
    use super::FileKind::{Other, Source, Support, Test};
    use super::*;

    #[test]
    fn tells_what_a_changed_file_is() {
        for (name, kind) in [
            ("src/a.ts", Source),
            ("packages/x/src/schema.json", Source),
            ("src/commands/test.ts", Source),
            ("src/latest/fixture-loader.ts", Source),
            ("src/a.test.ts", Test),
            ("src/a.spec.tsx", Test),
            ("src/setup.test.ts", Test),
            ("test/a.test.mjs", Test),
            ("src/a.test-d.ts", Support),
            ("test/repo.ts", Support),
            ("src/test-helpers.ts", Support),
            ("src/test-helpers/client.ts", Support),
            ("src/testUtils.ts", Support),
            ("src/testHelpers.tsx", Support),
            ("src/testFixtures.ts", Support),
            ("src/testSupport.ts", Support),
            ("src/test-setup.ts", Support),
            ("src/testSetup.ts", Support),
            ("src/setupTests.ts", Support),
            ("src/setup-tests.ts", Support),
            ("vitest.setup.ts", Support),
            ("jest.setup.js", Support),
            ("src/contest-utils.ts", Source),
            ("src/testament.ts", Source),
            ("src/setup.ts", Source),
            ("src/latestSetup.ts", Source),
            ("src/testing/render.ts", Source),
            ("src/__test_fixtures__/a.ts", Support),
            ("src/__mocks__/fs.ts", Support),
            ("src/__snapshots__/a.test.ts.snap", Support),
            ("pkg/a_test.go", Support),
            ("pkg/testdata/a.json", Support),
            ("app/test_a.py", Support),
            ("app/a_test.py", Support),
            ("app/conftest.py", Support),
            ("app/a_spec.rb", Support),
            ("app/ATest.java", Support),
            ("app/latest.py", Source),
            ("app/Latest.java", Source),
            ("package.json", Other),
            ("pnpm-lock.yaml", Other),
            ("Cargo.lock", Other),
            ("services/api/go.sum", Other),
            ("Gemfile.lock", Other),
            ("poetry.lock", Other),
            ("uv.lock", Other),
            ("Pipfile.lock", Other),
            ("composer.lock", Other),
            ("deno.lock", Other),
            ("flake.lock", Other),
            ("Cargo.toml", Source),
            ("go.mod", Source),
            ("vitest.config.ts", Other),
            ("app.config.json", Source),
            ("tsconfig.build.json", Other),
            ("docs/guide.md", Other),
            (".github/workflows/ci.yml", Other),
        ] {
            assert_eq!(file_kind(name), kind, "{name}");
        }
    }

    #[test]
    fn tells_which_files_decide_what_tools_make_of_the_code() {
        for (name, decides) in [
            ("pnpm-lock.yaml", true),
            ("deno.lock", true),
            ("tsconfig.json", true),
            ("vitest.config.ts", true),
            ("Cargo.lock", false),
            ("go.sum", false),
            ("src/a.ts", false),
        ] {
            assert_eq!(decides_code(name), decides, "{name}");
        }
    }
}
