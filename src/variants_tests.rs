use super::*;

fn all(text: &str) -> Lines {
    (1..=text.split('\n').count()).collect()
}

fn on(text: &str, file: &str, lines: &Lines) -> Vec<String> {
    variants(file, text, lines).into_iter().map(|one| format!("{}: {} -> {}", one.line, one.from, one.to)).collect()
}

fn changes(text: &str) -> Vec<String> {
    on(text, "a.ts", &all(text))
}

fn texts(text: &str, file: &str, line: usize) -> Vec<String> {
    variants(file, text, &Lines::from([line])).iter().map(|one| one.edit.apply(text)).collect()
}

const NONE: [&str; 0] = [];

#[test]
fn changes_each_condition() {
    assert_eq!(
        changes("if (a === c && b) {}\nconst e = d ? f : g;\n"),
        [
            "1: a === c && b -> true",
            "1: a === c && b -> false",
            "1: a === c && b -> a === c",
            "1: a === c && b -> b",
            "1: && -> ||",
            "1: === -> !==",
            "2: d -> true",
            "2: d -> false",
        ]
    );
}

#[test]
fn cuts_a_default_value_to_either_side() {
    assert_eq!(changes("const a = b ?? c;\n"), ["1: b ?? c -> b", "1: b ?? c -> c"]);
}

#[test]
fn does_not_make_a_loop_endless() {
    assert_eq!(changes("while (a && b) {}\nfor (; c; ) {}\n"), ["1: a && b -> a", "1: a && b -> b", "1: && -> ||"]);
}

#[test]
fn replaces_each_argument_by_the_next_one_of_its_kind() {
    assert_eq!(
        changes("f(a, b, {}, c);\nnew G(a, b);\nh(a, a);\ni(a, {});\n"),
        ["1: a -> b", "1: b -> c", "1: c -> b", "2: a -> b", "2: b -> a"]
    );
}

#[test]
fn takes_arguments_that_estree_names_alike_for_one_kind() {
    assert_eq!(changes("f(a.b, c[d]);\n"), ["1: a.b -> c[d]", "1: c[d] -> a.b"]);
    assert_eq!(changes("f(null, 1n, /a/);\n"), ["1: null -> 1n", "1: 1n -> /a/", "1: /a/ -> 1n"]);
}

#[test]
fn replaces_a_method_call_by_what_it_is_called_on() {
    assert_eq!(
        changes("const a = b.filter(c).slice(d);\nconst d = e.trim();\n"),
        ["1: b.filter(c).slice(d) -> b.filter(c)", "1: b.filter(c) -> b", "2: e.trim() -> e"]
    );
    assert_eq!(changes("d = f(a);\nd = a[b](c);\nd = new a.B(c);\n"), NONE);
}

#[test]
fn leaves_a_statement_that_is_a_line_by_itself_to_the_removal_of_the_line() {
    assert_eq!(changes("a.b();\na = b;\nthrow a;\n"), NONE);
    assert_eq!(changes("await a.b();\nc?.d();\n"), ["1: await a.b() -> a.b()", "2: ?. -> ."]);
}

#[test]
fn removes_each_element_of_an_array_other_than_one_on_a_line_of_its_own() {
    assert_eq!(changes("const a = [b, ...c, d];\n"), ["1: b,  -> ", "1: ...c,  -> ", "1: , d -> "]);
    assert_eq!(changes("const a = [\n  b,\n  c, d,\n  e\n];\n"), ["3: c,  -> ", "3: d,\n   -> "]);
    assert_eq!(changes("const a = [b,], [c] = d, e = [, f];\n"), ["1: b, -> "]);
    assert_eq!(changes("const a = [b, c, , d];\n"), ["1: b,  -> ", "1: , c -> "]);
}

#[test]
fn cuts_each_part_of_a_regex() {
    assert_eq!(changes("const a = /^b$/i;\n"), ["1: /^b$/i -> /b$/i", "1: /^b$/i -> /^b/i", "1: /^b$/i -> /^b$/"]);
}

#[test]
fn removes_each_property_of_an_object_other_than_one_on_a_line_of_its_own() {
    assert_eq!(changes("const a = { b, ...c, d: e };\n"), ["1: b,  -> ", "1: ...c,  -> ", "1: , d: e -> "]);
    assert_eq!(changes("const a = {\n  b,\n  c: d,\n};\nconst { e } = f({ g });\n"), ["5:  g  -> "]);
}

#[test]
fn removes_a_statement_that_shares_its_line_or_takes_several() {
    assert_eq!(changes("if (a) b();\n"), ["1: a -> true", "1: a -> false", "1: b(); -> ;"]);
    assert_eq!(changes("a.b(\n);\nthrow a(\n);\n"), ["1: a.b(\n); -> ;", "3: throw a(\n); -> ;"]);
}

#[test]
fn does_not_wait_for_a_promise() {
    assert_eq!(changes("const a = await b;\nc(await d);\n"), ["1: await b -> b", "2: await d -> d"]);
}

#[test]
fn empties_what_a_function_returns() {
    assert_eq!(changes("function a() { return b.c; }\n"), ["1: b.c -> undefined"]);
    assert_eq!(changes("const a = () => b(c);\nconst d = () => [e];\n"), ["1: b(c) -> undefined", "2: [e] -> []"]);
    assert_eq!(changes("const a = (b) => b.has(c);\n"), ["1: b.has(c) -> true", "1: b.has(c) -> false", "1: b.has(c) -> b"]);
    assert_eq!(changes("const a = (b) => b in c;\n"), ["1: b in c -> true", "1: b in c -> false"]);
    assert_eq!(changes("() => {};\n() => undefined;\n() => null;\nfunction a() { return; }\nconst b = () => ({});\n"), NONE);
}

#[test]
fn changes_numbers_and_booleans() {
    assert_eq!(
        changes("const a = 10, b = false, c = 0x1f, d = 0.5;\n"),
        ["1: 10 -> 11", "1: false -> true", "1: 0x1f -> 32", "1: 0.5 -> 1.5"]
    );
    assert_eq!(changes("const a = 1n, b = 1e300, c = null;\n"), NONE);
}

#[test]
fn moves_the_boundary_of_a_comparison() {
    assert_eq!(changes("while (b < c) {}\nwhile (b >= c) {}\n"), ["1: < -> <=", "2: >= -> >"]);
}

#[test]
fn settles_a_comparison_whose_result_goes_into_something_else() {
    assert_eq!(
        changes("const a = (b === c) !== (d < e);\n"),
        [
            "1: (b === c) !== (d < e) -> true",
            "1: (b === c) !== (d < e) -> false",
            "1: !== -> ===",
            "1: b === c -> true",
            "1: b === c -> false",
            "1: === -> !==",
            "1: d < e -> true",
            "1: d < e -> false",
            "1: < -> <=",
        ]
    );
    assert_eq!(changes("f(a in b);\n"), ["1: a in b -> true", "1: a in b -> false"]);
}

#[test]
fn does_not_settle_what_a_cut_settles_or_what_a_loop_waits_for() {
    assert_eq!(
        changes("const a = (b === c) && d;\n"),
        ["1: (b === c) && d -> (b === c)", "1: (b === c) && d -> d", "1: && -> ||", "1: === -> !=="]
    );
    assert_eq!(changes("while (a < b) {}\ndo {} while (a < b);\nfor (; a < b; ) {}\n"), ["1: < -> <=", "2: < -> <=", "3: < -> <="]);
}

#[test]
fn changes_arithmetic_other_than_the_joining_of_strings() {
    assert_eq!(
        changes("const a = b + c * d;\nlet e = -f;\ne += b;\ne ||= b;\ne++;\n"),
        ["1: + -> -", "1: * -> /", "2: -f -> f", "3: += -> -=", "4: ||= -> =", "5: ++ -> --"]
    );
    assert!(!changes("const a = \"\" + b + c, d = b + (`${c}` + e);\n").iter().any(|change| change.contains("+ ->")));
    assert_eq!(changes("for (;; a++) {}\n--b;\n"), ["2: -- -> ++"]);
}

#[test]
fn drops_a_negation_other_than_that_of_a_whole_condition() {
    assert_eq!(changes("const a = !b;\nif (!c) {}\n"), ["1: !b -> b", "2: !c -> true", "2: !c -> false"]);
}

#[test]
fn reads_on_without_a_check_for_null() {
    assert_eq!(changes("const a = b?.c, d = b?.[c], e = b?.();\n"), ["1: ?. -> .", "1: ?. -> ", "1: ?. -> "]);
    assert_eq!(texts("a = b?.c?.[d];\n", "a.ts", 1), ["a = b?.c[d];\n", "a = b.c?.[d];\n"]);
}

#[test]
fn swaps_a_method_for_its_counterpart() {
    assert_eq!(
        changes("const a = b.startsWith(c), d = Math.min(e), f = b.some(g);\n"),
        ["1: startsWith -> endsWith", "1: min -> max", "1: some -> every"]
    );
}

#[test]
fn empties_strings() {
    assert_eq!(changes("const a = \"b\", c = `d${e}`, f = '', g = ``;\n"), ["1: \"b\" -> \"\"", "1: `d${e}` -> ``"]);
}

#[test]
fn leaves_alone_strings_that_name_something_are_types_or_are_for_people_to_read() {
    let names = [
        r#""use strict";"#,
        r#"import a from "b";"#,
        r#"export * from "b";"#,
        r#"export { x } from "b";"#,
        r#"const c = import("b");"#,
        r#"let d: "e" | -1 | true;"#,
        r#"const f = typeof g === "string";"#,
        r#"throw new Error("no such file");"#,
        r#"const h = "the name of the file";"#,
        r#"const i = `the name of ${j}`;"#,
        r#"interface K { "l-m": 1 }"#,
        r#"enum N { "o-p" }"#,
        r#"class Q { "r-s" = t; "u-v"() {} }"#,
    ];
    let emptied = |change: &&String| ["-> \"\"", "-> ``", "-> 2", ": true -> false"].iter().any(|end| change.ends_with(end));
    assert_eq!(changes(&(names.join("\n") + "\n")).iter().filter(emptied).collect::<Vec<_>>(), NONE);
    assert_eq!(changes("const a = { \"b-c\": d, e: f };\n"), ["1: \"b-c\": d,  -> ", "1: , e: f -> "]);
    assert_eq!(changes("const a = \"for (const b of the) {\";\n").len(), 1);
}

#[test]
fn gives_the_whole_text_of_each_with_only_the_change_in_it() {
    let text = "/* 空振り 🏏 */ if (a == b) {}\r\nstop();\r\n";
    let expected = [("a == b", "true"), ("a == b", "false"), ("==", "!=")].map(|(from, to)| text.replacen(from, to, 1));
    assert_eq!(texts(text, "a.js", 1), expected);
}

#[test]
fn swaps_the_operator_not_one_in_a_comment_beside_it() {
    assert_eq!(texts("a /* && */ // &&\n  && b;\n", "a.ts", 2), ["a /* && */ // &&\n  || b;\n"]);
}

#[test]
fn keeps_to_the_lines_it_is_given_going_by_where_the_change_starts() {
    let text = "if (\n  a &&\n  b\n) {\n  f(\n    c,\n    d,\n  );\n}\n";
    assert_eq!(on(text, "a.ts", &Lines::from([3, 7])), ["7: d -> c"]);
    assert_eq!(on(text, "a.ts", &Lines::from([1, 4])), NONE);
}

#[test]
fn leaves_out_a_change_that_changes_nothing_repeats_another_or_does_not_parse() {
    assert_eq!(changes("if (true) {}\n"), ["1: true -> false"]);
    assert_eq!(changes("if (a && a) go();\n").iter().filter(|change| change.ends_with("-> a")).count(), 1);
    assert!(changes("a ?? (b || c);\n").contains(&"1: || -> &&".to_owned()));
    assert_eq!(changes("a || function () {};\n"), ["1: a || function () {} -> a", "1: || -> &&"]);
    assert_eq!(changes("f(...a, ...b);\n"), ["1: ...a -> ...b", "1: ...b -> ...a"]);
}

#[test]
fn reads_jsx_and_nothing_it_has_no_parser_for() {
    let jsx = "const a = b ? <p>{c}</p> : null;\n";
    assert_eq!(on(jsx, "a.tsx", &all(jsx)), ["1: b -> true", "1: b -> false"]);
    assert_eq!(on("if (a && b) {}\n", "a.go", &Lines::from([1])), NONE);
    assert_eq!(changes("if (a && b) {\n"), NONE);
}

fn around(text: &str, line: usize, file: &str) -> Vec<usize> {
    lines_around(file, text, &Lines::from([line])).into_iter().collect()
}

#[test]
fn gives_the_lines_of_the_innermost_function() {
    let nested = "const a = () => {\n  b();\n  function c() {\n    d();\n  }\n  e();\n};\nf();\n";
    for (line, lines) in [(4, &[3, 4, 5][..]), (5, &[3, 4, 5]), (6, &[1, 2, 3, 4, 5, 6, 7]), (8, &[])] {
        assert_eq!(around(nested, line, "a.ts"), lines);
    }
    assert_eq!(around("a(function () {\n  b();\n});\n", 2, "a.ts"), [1, 2, 3]);
}

#[test]
fn gives_no_lines_of_a_long_function_or_in_another_language() {
    let long = |lines: usize| format!("() => {{\n{}}}\n", "a();\n".repeat(lines - 2));
    assert_eq!(around(&long(60), 2, "a.ts").len(), 60);
    assert_eq!(around(&long(61), 2, "a.ts").len(), 0);
    assert_eq!(around("func a() {\n  b()\n}\n", 2, "a.go").len(), 0);
}
