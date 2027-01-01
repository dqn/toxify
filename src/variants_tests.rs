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
        ["1: a === c && b -> false", "1: a === c && b -> a === c", "1: a === c && b -> b", "2: d -> true", "2: d -> false",]
    );
}

#[test]
fn settles_both_sides_of_a_logical_operator_the_way_no_side_alone_does() {
    assert_eq!(changes("if (a || b) {}\n"), ["1: a || b -> true", "1: a || b -> a", "1: a || b -> b"]);
    assert_eq!(
        changes("const a = b === c && d !== e;\n"),
        ["1: b === c && d !== e -> false", "1: b === c && d !== e -> b === c", "1: b === c && d !== e -> d !== e"]
    );
    // The outer one settles the inner one too.
    assert_eq!(changes("if (a && b && c) {}\n").iter().filter(|change| change.ends_with("-> false")).count(), 1);
}

#[test]
fn cuts_a_default_value_to_either_side_and_changes_what_it_is_for() {
    assert_eq!(changes("const a = b ?? c;\n"), ["1: b ?? c -> b", "1: b ?? c -> c", "1: ?? -> ||"]);
    assert_eq!(changes("const a = b || c;\n"), ["1: b || c -> b", "1: b || c -> c", "1: || -> ??"]);
    // Both give the same for these.
    for same in ["\"\"", "0", "false", "null", "undefined"] {
        assert!(
            !changes(&format!("const a = b ?? {same}, c = d || {same};\n"))
                .iter()
                .any(|change| change.contains("?? ->") || change.contains("|| ->"))
        );
    }
}

#[test]
fn does_not_make_a_loop_endless() {
    assert_eq!(changes("while (a && b) {}\nfor (; c; ) {}\n"), ["1: a && b -> a", "1: a && b -> b"]);
    assert_eq!(changes("while (!a) {}\nwhile (a !== b) {}\n"), ["1: !a -> a", "2: !== -> ==="]);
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
    assert_eq!(changes("f(null, 1n, /a/);\n"), ["1: null -> 1n", "1: 1n -> /a/", "1: /a/ -> 1n", "1: 1n -> 2n"]);
}

#[test]
fn replaces_a_method_call_by_what_it_is_called_on() {
    assert_eq!(
        changes("const a = b.filter(c).slice(d);\nconst d = e.trim();\n"),
        ["1: b.filter(c).slice(d) -> b.filter(c)", "1: b.filter(c) -> b", "2: e.trim() -> e"]
    );
    assert_eq!(changes("d = f(a);\nd = a[b](c);\nd = new a.B(c);\n"), NONE);
    // Nothing takes a namespace or a class for the result of the call.
    assert_eq!(changes("d = Object.keys(a);\nd = JSON.parse(b);\n"), NONE);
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
    assert_eq!(changes("const a = [];\n"), ["1: [] -> [undefined]"]);
    assert_eq!(changes("const a = [b, c, , d];\n"), ["1: b,  -> ", "1: , c -> "]);
}

#[test]
fn does_not_copy_what_is_copied() {
    assert_eq!(changes("const a = [...b];\n"), ["1: [...b] -> b", "1: ...b -> "]);
    assert_eq!(changes("const a = { ...b };\n"), ["1: { ...b } -> b", "1:  ...b  -> "]);
    // What is beside it does not take a part of it.
    assert_eq!(texts("a = [...b || c].length;\n", "a.ts", 1)[0], "a = (b || c).length;\n");
    assert_eq!(texts("a = { ...b ?? c }.d;\n", "a.ts", 1)[0], "a = (b ?? c).d;\n");
    assert_eq!(texts("a = [...b.c].length;\n", "a.ts", 1)[0], "a = b.c.length;\n");
    assert_eq!(changes("a = [...b || c].length;\n")[0], "1: [...b || c] -> b || c");
}

#[test]
fn replaces_only_the_first_match_of_a_regex() {
    let found = changes("a.replace(/b/g, c);\na.matchAll(/b/g);\nd = /b/g;\n");
    assert_eq!(found, ["1: /b/g -> /b/"]);
}

#[test]
fn cuts_each_part_of_a_regex() {
    assert_eq!(changes("const a = /^b$/i;\n"), ["1: /^b$/i -> /b$/i", "1: /^b$/i -> /^b/i", "1: /^b$/i -> /^b$/"]);
}

#[test]
fn cuts_each_part_of_a_regex_that_a_string_holds() {
    assert_eq!(
        changes("const a = new RegExp(`^${b}c$`, \"gm\");\n"),
        ["1: `^${b}c$` -> `${b}c$`", "1: `^${b}c$` -> `^${b}c`", "1: \"gm\" -> \"g\"", "1: `^${b}c$` -> ``", "1: \"gm\" -> \"\"",]
    );
    assert_eq!(
        changes("const a = RegExp('^\\\\d\\x24');\n"),
        ["1: '^\\\\d\\x24' -> '\\\\d\\x24'", "1: '^\\\\d\\x24' -> '^[^]\\x24'", "1: '^\\\\d\\x24' -> '^\\\\d'", "1: '^\\\\d\\x24' -> \"\""]
    );
    // What the template puts in goes with the class or the alternative around it, and can be a count.
    assert_eq!(
        changes("const a = new RegExp(`[${b}]|c{${d}}`);\n"),
        [
            "1: `[${b}]|c{${d}}` -> `[^]|c{${d}}`",
            "1: `[${b}]|c{${d}}` -> `c{${d}}`",
            "1: `[${b}]|c{${d}}` -> `[${b}]`",
            "1: `[${b}]|c{${d}}` -> ``"
        ]
    );
    assert_eq!(changes("const a = new RegExp(b), c = new Set(`^d`);\n"), ["1: `^d` -> ``"]);
}

#[test]
fn does_not_have_a_template_put_in_what_it_did_not() {
    assert!(!changes("const a = new RegExp(`b\\\\$$^{c}`);\n").iter().any(|change| change.ends_with("$${c}`")));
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
    assert_eq!(changes("const a = (b) => b.has(c);\n"), ["1: b.has(c) -> true", "1: b.has(c) -> false"]);
    assert_eq!(changes("const a = (b) => b in c;\n"), ["1: b in c -> true", "1: b in c -> false"]);
    assert_eq!(changes("() => {};\n() => undefined;\n() => null;\nfunction a() { return; }\nconst b = () => ({});\n"), NONE);
}

#[test]
fn empties_what_a_function_returns_going_by_its_type() {
    for (kind, empty) in [
        ("string", "\"\""),
        ("number", "0"),
        ("b.C[]", "[]"),
        ("Array<b.C>", "[]"),
        ("string | undefined", "undefined"),
        ("b.C", "undefined"),
    ] {
        assert_eq!(changes(&format!("function a(): {kind} {{ return b; }}\n")), [format!("1: b -> {empty}")]);
        assert_eq!(changes(&format!("const a = (): {kind} => b;\n")), [format!("1: b -> {empty}")]);
        assert_eq!(changes(&format!("const a = async (): Promise<{kind}> => b;\n")), [format!("1: b -> {empty}")]);
    }
    assert_eq!(changes("function a(): boolean { return b; }\n"), ["1: b -> true", "1: b -> false"]);
    // The type of the function around it is not its own.
    assert_eq!(changes("function a(): string { return b(() => c); }\n"), ["1: b(() => c) -> \"\"", "1: c -> undefined"]);
}

#[test]
fn changes_numbers_and_booleans() {
    assert_eq!(
        changes("const a = 10, b = false, c = 0x1f, d = 0.5;\n"),
        ["1: 10 -> 11", "1: false -> true", "1: 0x1f -> 32", "1: 0.5 -> 1.5"]
    );
    assert_eq!(changes("const a = 1n, b = 1e300, c = null;\n"), ["1: 1n -> 2n"]);
}

#[test]
fn moves_the_boundary_of_a_comparison() {
    assert_eq!(changes("while (b < c) {}\nwhile (b >= c) {}\n"), ["1: < -> <=", "2: >= -> >"]);
}

#[test]
fn moves_a_comparison_as_little_as_each_test_of_it_can_tell() {
    assert_eq!(changes("const a = b > c;\n"), ["1: b > c -> false", "1: > -> >=", "1: > -> !="]);
    assert_eq!(changes("if (b <= c) {}\n"), ["1: b <= c -> true", "1: <= -> <", "1: <= -> =="]);
    assert_eq!(changes("const a = b === 1;\n"), ["1: b === 1 -> false", "1: === -> <=", "1: === -> >="]);
    assert_eq!(changes("const a = b !== 1;\n"), ["1: b !== 1 -> true", "1: !== -> <", "1: !== -> >"]);
    // A count is never less than nothing.
    assert_eq!(changes("const a = b.length > 0;\n"), ["1: b.length > 0 -> true", "1: b.length > 0 -> false", "1: 0 -> 1"]);
    assert_eq!(changes("const a = b.size === 0;\n"), ["1: b.size === 0 -> true", "1: b.size === 0 -> false"]);
}

#[test]
fn leaves_what_an_equality_compares_with_to_the_change_of_its_result() {
    assert_eq!(changes("const a = b === \"c\";\n"), ["1: b === \"c\" -> true", "1: b === \"c\" -> false"]);
}

#[test]
fn settles_a_comparison_whose_result_goes_into_something_else() {
    assert_eq!(
        changes("const a = (b === c) !== (d < e);\n"),
        [
            "1: (b === c) !== (d < e) -> true",
            "1: (b === c) !== (d < e) -> false",
            "1: b === c -> true",
            "1: b === c -> false",
            "1: d < e -> false",
            "1: < -> <=",
            "1: < -> !=",
        ]
    );
    assert_eq!(changes("f(a in b);\n"), ["1: a in b -> true", "1: a in b -> false"]);
}

#[test]
fn does_not_settle_what_a_cut_settles_or_what_a_loop_waits_for() {
    assert_eq!(changes("const a = (b === c) && d;\n"), ["1: (b === c) && d -> (b === c)", "1: (b === c) && d -> d"]);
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
    assert_eq!(changes("for (;; a++, b -= 1, (c = c + d)) {}\n"), ["1: 1 -> 2"]);
}

#[test]
fn changes_how_bits_are_put_together() {
    assert_eq!(
        changes("const a = b & c, d = b ^ c, e = b << c, f = b >>> c;\n"),
        ["1: & -> |", "1: ^ -> |", "1: << -> >>", "1: >>> -> >>"]
    );
    assert_eq!(
        changes("a |= b;\na ^= b;\na >>= b;\na %= b;\na **= b;\n"),
        ["1: |= -> &=", "2: ^= -> |=", "3: >>= -> <<=", "4: %= -> *=", "5: **= -> *="]
    );
}

#[test]
fn drops_what_is_joined_to_a_string() {
    assert_eq!(changes("const a = \"b\" + c;\n"), ["1: \"b\" + c -> \"b\"", "1: \"b\" -> \"\""]);
    assert_eq!(changes("const a = b + \"c\";\n"), ["1: \"c\" -> \"\""]);
}

#[test]
fn gives_a_number_before_or_after_it_changes() {
    assert_eq!(changes("const a = b++;\nc(--d);\n"), ["1: b++ -> ++b", "1: ++ -> --", "2: --d -> d--", "2: -- -> ++"]);
}

#[test]
fn keeps_what_it_puts_in_place_apart_from_what_is_beside_it() {
    assert_eq!(texts("d = c+a++;\n", "a.ts", 1), ["d = c-a++;\n", "d = c+ ++a;\n", "d = c+a--;\n"]);
    assert_eq!(texts("d = a-++b;\n", "a.ts", 1), ["d = a+ ++b;\n", "d = a-b++;\n", "d = a- --b;\n"]);
    assert_eq!(texts("function f(a) { return-a }\n", "a.ts", 1), ["function f(a) { return a }\n"]);
    assert_eq!(texts("function f(a) { return!a }\n", "a.ts", 1), ["function f(a) { return true }\n", "function f(a) { return false }\n"]);
    assert_eq!(changes("function f(a) { return-a }\n"), ["1: -a -> a"]);
}

#[test]
fn keeps_as_an_expression_what_would_be_read_as_a_statement() {
    // `{` starts a block where an arrow function starts what it gives.
    assert_eq!(texts("const a = () => b || {};\n", "a.ts", 1), ["const a = () => b;\n", "const a = () => ({});\n"]);
    assert_eq!(texts("const a = async () => await { b: c };\n", "a.ts", 1)[1], "const a = async () => ({ b: c });\n");
    assert_eq!(changes("const a = () => b || {};\n"), ["1: b || {} -> b", "1: b || {} -> {}"]);
    // A blank comes first where the code starts with `(` too, so that the first difference, which the ID has, stays.
    assert_eq!(texts("const a = () => (b) ?? { c };\n", "a.ts", 1)[1], "const a = () =>  ({ c });\n");
    assert_eq!(texts("const a = () => b || function () {};\n", "a.ts", 1)[1], "const a = () => function () {};\n");
    // Where a statement starts, `function` and `class` start a declaration as well.
    assert_eq!(texts("a || { b: c() };\n", "a.ts", 1)[1], "({ b: c() });\n");
    assert_eq!(texts("a || function b() {};\n", "a.ts", 1)[1], "(function b() {});\n");
    assert_eq!(texts("a || class B {};\n", "a.ts", 1)[1], "(class B {});\n");
    assert_eq!(texts("a && function () {}();\n", "a.ts", 1), ["a;\n", "(function () {}());\n"]);
}

#[test]
fn settles_a_negation_unless_something_else_does() {
    assert_eq!(changes("const a = !b;\nif (!c) {}\n"), ["1: !b -> true", "1: !b -> false", "2: !c -> true", "2: !c -> false"]);
    assert_eq!(changes("const a = !!b;\n"), ["1: !!b -> true", "1: !!b -> false"]);
    assert_eq!(changes("const a = b && !c;\n"), ["1: b && !c -> b", "1: b && !c -> !c"]);
}

#[test]
fn reads_on_without_a_check_for_null() {
    assert_eq!(changes("const a = b?.c, d = b?.[c], e = b?.();\n"), ["1: ?. -> .", "1: ?. -> ", "1: ?. -> "]);
    assert_eq!(texts("a = b?.c?.[d];\n", "a.ts", 1), ["a = b?.c[d];\n", "a = b.c?.[d];\n"]);
    assert_eq!(texts("a = b?.<T>(c?.d);\n", "a.ts", 1), ["a = b<T>(c?.d);\n", "a = b?.<T>(c.d);\n"]);
}

#[test]
fn swaps_a_method_for_its_counterpart() {
    assert_eq!(
        changes("const a = b.startsWith(c), d = Math.min(e), f = b.some(g);\n"),
        ["1: startsWith -> endsWith", "1: min -> max", "1: some -> every"]
    );
    assert_eq!(changes("const a = Math.floor(b);\n"), ["1: floor -> ceil"]);
    let private = "class A { #min() {} #max() {} b() { c(this.#min(d)); } }\n";
    assert_eq!(texts(private, "a.ts", 1)[1], private.replace("this.#min", "this.#max"));
}

#[test]
fn empties_strings_and_fills_empty_ones() {
    assert_eq!(
        changes("const a = \"b\", c = `d${e}`, f = '', g = ``;\n"),
        ["1: \"b\" -> \"\"", "1: `d${e}` -> ``", "1: '' -> \"karaburi\""]
    );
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
        r#"import w from "./w.json" with { "type": "json" };"#,
        r#"export { default as y } from "./y.json" with { type: "json" };"#,
        r#"import z = require("z");"#,
        r#"declare module "a-b" {}"#,
    ];
    let emptied = |change: &&String| ["-> \"\"", "-> ``", "-> 2", ": true -> false"].iter().any(|end| change.ends_with(end));
    assert_eq!(changes(&(names.join("\n") + "\n")).iter().filter(emptied).collect::<Vec<_>>(), NONE);
    assert_eq!(changes("const a = { \"b-c\": d, e: f };\n"), ["1: \"b-c\": d,  -> ", "1: , e: f -> "]);
    assert_eq!(changes("const a = \"for (const b of the) {\";\n").len(), 1);
    // The options of an `import()` name something as the attributes of an `import` do, and keep their shape.
    assert_eq!(changes("const a = import(\"./b.json\", { with: { type: \"json\", ...c } });\n"), NONE);
    assert_eq!(changes("const a = import(b, { with: { type: c ? \"\" : `css` } });\n"), ["1: c -> true", "1: c -> false"]);
    let after = changes("import(a, { with: { type: \"json\" } }).then(() => ({ b: \"c\" }));\n");
    assert!(after.contains(&"1: \"c\" -> \"\"".to_owned()) && !after.iter().any(|change| change.contains("json")), "{after:?}");
}

#[test]
fn gives_the_whole_text_of_each_with_only_the_change_in_it() {
    let text = "/* 空振り 🏏 */ if (a == b) {}\r\nstop();\r\n";
    let expected = [("a == b", "true"), ("a == b", "false")].map(|(from, to)| text.replacen(from, to, 1));
    assert_eq!(texts(text, "a.js", 1), expected);
}

#[test]
fn swaps_the_operator_not_one_in_a_comment_beside_it() {
    assert_eq!(texts("a /* * */ // *\n  * b;\n", "a.ts", 2), ["a /* * */ // *\n  / b;\n"]);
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
    assert!(!changes("a || (b && c) || d;\n").iter().any(|change| change.starts_with("1: || -> ??")));
    assert_eq!(changes("f(...a, ...b);\n"), ["1: ...a -> ...b", "1: ...b -> ...a"]);
}

#[test]
fn reads_jsx_and_nothing_it_has_no_parser_for() {
    let jsx = "const a = b ? <p>{c}</p> : null;\n";
    assert_eq!(on(jsx, "a.tsx", &all(jsx)), ["1: b -> true", "1: b -> false"]);
    assert_eq!(on("if (a && b) {}\n", "a.go", &Lines::from([1])), NONE);
    assert_eq!(changes("if (a && b) {\n"), NONE);
}

#[test]
fn has_another_edit_that_does_the_same_for_each_side_of_a_conditional() {
    let text = "const a = () => (b\n  ? { c }\n  : d // e\n    ? f\n    : g);\nif (h) {}\n";
    let found = variants("a.ts", text, &all(text));
    let alike = found.iter().filter_map(|one| Some((one.to.as_str(), one.alike.as_ref()?.apply(text))));
    assert_eq!(
        alike.collect::<Vec<_>>(),
        [
            ("true", "const a = () => ((\n{ c }\n\n\n));\nif (h) {}\n".to_owned()),
            ("false", "const a = () => ((\n\nd // e\n    ? f\n    : g));\nif (h) {}\n".to_owned()),
            ("true", "const a = () => (b\n  ? { c }\n  : (\nf\n));\nif (h) {}\n".to_owned()),
            ("false", "const a = () => (b\n  ? { c }\n  : (\n\ng));\nif (h) {}\n".to_owned()),
        ]
    );
}
