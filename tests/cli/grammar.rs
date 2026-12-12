use super::support::*;

#[test]
fn flex_and_bison_build_and_regenerate_an_expression_parser() {
    if !have("flex") || !have("bison") {
        return;
    }
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/flex-bison");
    let p = Project::copy_example(&example);
    let output = p.ok(&["run", "--release"]);
    assert!(output.contains("flex src/libs/calc/scanner.l"), "{output}");
    assert!(output.contains("bison src/libs/calc/parser.y"), "{output}");
    assert!(output.lines().any(|line| line == "42"), "{output}");
    assert!(p.ok(&["test", "--release"]).contains("1 passed; 0 failed"));
    assert!(!p.ok(&["build", "--release"]).contains("Generating"));

    let header = "build/release/gen/libs/calc/grammar/parser.tab.h";
    p.remove(header);
    let output = p.ok(&["build", "--release"]);
    assert!(output.contains("bison src/libs/calc/parser.y"), "{output}");
    assert!(p.exists(header));
    assert!(!output.contains("flex src/libs/calc/scanner.l"), "{output}");

    let parser = "src/libs/calc/parser.y";
    let rules = fs::read_to_string(p.dir.join(parser)).unwrap();
    p.write(parser, &rules.replace("$1 + $3", "$1 * $3"));
    let output = p.ok(&["run", "--release"]);
    assert!(output.lines().any(|line| line == "440"), "{output}");

    if have("cmake") && have("ninja") {
        p.write(parser, &rules);
        p.ok(&["export-cmake"]);
        let cmake = |args: &[&str]| {
            let output = Command::new("cmake")
                .args(args)
                .current_dir(&p.dir)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output));
        };
        cmake(&[
            "-S",
            ".",
            "-B",
            "build-cmake",
            "-G",
            "Ninja",
            "-DCMAKE_BUILD_TYPE=Release",
        ]);
        cmake(&["--build", "build-cmake"]);
        let tests = Command::new("ctest")
            .args(["--test-dir", "build-cmake", "--output-on-failure"])
            .current_dir(&p.dir)
            .output()
            .unwrap();
        assert!(tests.status.success(), "{}", text(&tests));
    }
}

#[test]
fn cpp_flex_and_bison_restore_a_missing_location_header() {
    if !have("flex") || !have("bison") {
        return;
    }
    let p = Project::temporary("cpp-grammar");
    p.write(
        "src/bin/parse/scanner.lpp",
        r#"%option noyywrap
%{
#include <cstdlib>
%}
%%
[0-9]+      return std::atoi(YYText());
[ \t\n]+    ;
.           return -1;
%%
"#,
    )
    .write(
        "src/bin/parse/parser.ypp",
        r#"%skeleton "lalr1.cc"
%locations
%define api.value.type {int}
%parse-param { yyFlexLexer& scanner } { int& result }
%lex-param { yyFlexLexer& scanner }
%code requires { class yyFlexLexer; }
%code {
#include <FlexLexer.h>
static int yylex(int* value, yy::parser::location_type*, yyFlexLexer& scanner) {
    *value = scanner.yylex();
    return *value > 0 ? yy::parser::token::VALUE : *value;
}

}
%token VALUE
%%
start: VALUE { result = $1; };
%%
void yy::parser::error(const location_type&, const std::string&) {}
"#,
    )
    .write(
        "src/bin/parse/main.cpp",
        r#"#include <parser.tab.hpp>
#include <FlexLexer.h>
#include <sstream>

int main() {
    std::istringstream input("42");
    yyFlexLexer scanner(&input);
    int result = 0;
    return yy::parser(scanner, result).parse() || result != 42;
}
"#,
    );
    let run = || p.ok(&["run", "--release", "-j4"]);
    assert!(run().contains("flex src/bin/parse/scanner.lpp"));
    let location = "build/release/gen/bin/parse/grammar/parser.bison/location.hh";
    assert!(p.exists(location));
    assert!(!run().contains("Generating"));
    p.remove(location);
    let regenerated = run();
    assert!(regenerated.contains("bison src/bin/parse/parser.ypp"));
    assert!(!regenerated.contains("Generating flex"));
    assert!(p.exists(location));
}

#[test]
fn c_grammar_skeletons_build_as_cpp_with_a_reentrant_scanner_header() {
    if !have("flex") || !have("bison") {
        return;
    }
    let p = Project::temporary("reentrant-cpp-grammar");
    p.write(
        "src/bin/check/scanner.lpp",
        r#"%option reentrant noyywrap
%{
#include <string>
%}
%%
. return static_cast<int>(std::string(yytext).size());
%%
"#,
    )
    .write(
        "src/bin/check/parser.ypp",
        r#"%language "c"
%{
#include <string>
static int yylex() { return static_cast<int>(std::string{}.size()); }
static void yyerror(const char*) {}
%}
%%
input: %empty ;
%%
"#,
    )
    .write(
        "src/bin/check/main.cpp",
        r#"#include <parser.tab.hpp>
#include <scanner.lex.hpp>

int main() {
    yyscan_t scanner{};
    if (yylex_init(&scanner)) {
        return 1;
    }
    yy_scan_string("x", scanner);
    const int token = yylex(scanner);
    yylex_destroy(scanner);
    return token != 1 || yyparse() != 0;
}
"#,
    );
    let run = || p.ok(&["run", "--release", "-j4"]);
    assert!(run().contains("Generating flex"));
    let header = "build/release/gen/bin/check/grammar/scanner.lex.hpp";
    assert!(p.exists(header));
    assert!(!run().contains("Generating"));
    p.remove(header);
    assert!(run().contains("Generating flex"));
    assert!(p.exists(header));
}
