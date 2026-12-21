//! What a SystemVerilog file defines and which packages it uses, found by
//! its tokens, without parsing it: enough to order a design's files.

use std::collections::BTreeSet;

/// What a file defines and uses.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Unit {
    /// Its modules, packages and interfaces: each kind, and name.
    pub defines: Vec<(&'static str, String)>,
    /// The packages it names, as `name::`.
    pub uses: BTreeSet<String>,
}

pub(crate) fn scan(text: &str) -> Unit {
    let tokens = tokens(text);
    let mut unit = Unit::default();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i] {
            Token::Word(word) => {
                let kind = match word {
                    "module" | "macromodule" => Some("module"),
                    "package" => Some("package"),
                    "interface" if tokens.get(i + 1) != Some(&Token::Word("class")) => {
                        Some("interface")
                    }
                    _ => None,
                };
                if let Some(kind) = kind {
                    let mut j = i + 1;
                    if matches!(tokens.get(j), Some(Token::Word("automatic" | "static"))) {
                        j += 1;
                    }
                    if let Some(Token::Word(name)) = tokens.get(j) {
                        unit.defines.push((kind, (*name).to_owned()));
                        i = j;
                    }
                } else if tokens.get(i + 1) == Some(&Token::Scope) && !matches!(word, "std") {
                    unit.uses.insert(word.to_owned());
                }
            }
            Token::Scope | Token::Other => {}
        }
        i += 1;
    }
    let defined: BTreeSet<_> = unit.defines.iter().map(|(_, n)| n.clone()).collect();
    unit.uses.retain(|u| !defined.contains(u));
    unit
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Scope,
    Other,
}

/// Its identifiers and `::`; comments, strings, compiler directives and
/// everything else are dropped or folded into `Other`.
fn tokens(text: &str) -> Vec<Token<'_>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    while i < bytes.len() {
        let b = bytes[i];
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            i += rest.iter().position(|&c| c == b'\n').unwrap_or(rest.len());
        } else if rest.starts_with(b"/*") {
            i += rest
                .windows(2)
                .skip(2)
                .position(|w| w == b"*/")
                .map_or(rest.len(), |p| p + 4);
        } else if b == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                i += if bytes[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
            tokens.push(Token::Other);
        } else if rest.starts_with(b"::") {
            tokens.push(Token::Scope);
            i += 2;
        } else if b == b'`' || b == b'\\' {
            // A directive or macro, or an escaped identifier: neither names
            // a package.
            i += 1;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && (b == b'\\' || word(bytes[i]))
            {
                i += 1;
            }
            tokens.push(Token::Other);
        } else if word(b) && !b.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && word(bytes[i]) {
                i += 1;
            }
            // Only ASCII bytes are in a word, so it is on char boundaries.
            tokens.extend(text.get(start..i).map(Token::Word));
        } else if word(b) {
            // A number, with any base and digits after it.
            while i < bytes.len() && (word(bytes[i]) || bytes[i] == b'\'') {
                i += 1;
            }
            tokens.push(Token::Other);
        } else {
            if !b.is_ascii_whitespace() {
                tokens.push(Token::Other);
            }
            i += 1;
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses(unit: &Unit) -> Vec<&str> {
        unit.uses.iter().map(String::as_str).collect()
    }

    #[test]
    fn definitions() {
        let unit = scan(
            "package automatic a_pkg; endpackage\n\
             module m #(parameter int W = 8) (input logic clk); endmodule : m\n\
             interface bus; endinterface\n\
             interface class shape; endclass",
        );
        assert_eq!(
            unit.defines,
            [
                ("package", "a_pkg".to_owned()),
                ("module", "m".to_owned()),
                ("interface", "bus".to_owned())
            ]
        );
    }

    #[test]
    fn uses_of_packages() {
        let unit = scan(
            "module m import a_pkg::*; (input b_pkg::t x);\n\
             localparam int N = c_pkg::N + 8'hff;\n\
             initial std::randomize(x);\n\
             endmodule",
        );
        assert_eq!(uses(&unit), ["a_pkg", "b_pkg", "c_pkg"]);
    }

    #[test]
    fn a_package_using_itself_is_no_use() {
        let unit = scan("package p; typedef int t; localparam p::t X = 0; endpackage");
        assert!(unit.uses.is_empty());
    }

    #[test]
    fn comments_strings_and_directives_are_skipped() {
        let unit = scan(
            "// import a_pkg::*;\n\
             /* module ghost; b_pkg::x */\n\
             `include \"c_pkg.svh\"\n\
             `define USE d_pkg::x\n\
             initial $display(\"e_pkg::x \\\" f_pkg::y\");\n\
             module real_one; endmodule",
        );
        assert_eq!(unit.defines, [("module", "real_one".to_owned())]);
        // A macro's body is not seen through: `d_pkg` is a word after a
        // directive.
        assert_eq!(uses(&unit), ["d_pkg"]);
    }
}
