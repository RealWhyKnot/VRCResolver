from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

ABBREVIATIONS = frozenset(
    {
        "acc",
        "amp",
        "anim",
        "arr",
        "attr",
        "attrs",
        "av",
        "avail",
        "bg",
        "btn",
        "buf",
        "bufs",
        "bv",
        "bw",
        "calc",
        "cb",
        "cfg",
        "ch",
        "cid",
        "cids",
        "clen",
        "cmd",
        "cmds",
        "cnt",
        "col",
        "cond",
        "conf",
        "conn",
        "conns",
        "cp",
        "cpy",
        "ct",
        "ctx",
        "cur",
        "curr",
        "cv",
        "db",
        "dbg",
        "decl",
        "def",
        "del",
        "dep",
        "deps",
        "desc",
        "dest",
        "doe",
        "doy",
        "dst",
        "dup",
        "elem",
        "errs",
        "ev",
        "evt",
        "ex",
        "exe",
        "exes",
        "exp",
        "ext",
        "fb",
        "fg",
        "frac",
        "func",
        "fut",
        "hb",
        "hdr",
        "hdrs",
        "hms",
        "hndl",
        "hq",
        "hr",
        "idx",
        "img",
        "inst",
        "int",
        "lang",
        "lbl",
        "lim",
        "loc",
        "lst",
        "mem",
        "mf",
        "mgr",
        "misc",
        "mp",
        "msg",
        "msgs",
        "mtx",
        "mul",
        "nr",
        "num",
        "nums",
        "obj",
        "objs",
        "ops",
        "opt",
        "opts",
        "orig",
        "out",
        "ov",
        "perf",
        "perm",
        "perms",
        "pkg",
        "pos",
        "prev",
        "prop",
        "props",
        "qs",
        "rc",
        "rcv",
        "reg",
        "rel",
        "rem",
        "rep",
        "req",
        "reqs",
        "res",
        "resp",
        "ret",
        "rng",
        "rt",
        "rx",
        "sb",
        "sec",
        "seg",
        "sel",
        "semi",
        "sig",
        "snap",
        "sp",
        "src",
        "srv",
        "st",
        "sub",
        "svc",
        "sz",
        "tmp",
        "tok",
        "tx",
        "ua",
        "util",
        "ux",
        "val",
        "vals",
        "var",
        "ver",
        "wc",
        "wnd",
        "ymd",
        "yoe",
    }
)
DECLARING_KEYWORDS = frozenset({"struct", "enum", "union", "trait", "type", "mod", "const", "static"})
CLOSURE_OPENERS = frozenset({"(", ",", "=", "move", "return", "{", ";", "=>", "async"})
PATTERN_WORDS = frozenset({"mut", "ref", "box"})
TOKEN = re.compile(
    r"""
    (?P<space>\s+)
    | (?P<line_comment>//[^\n]*)
    | (?P<block_comment>/\*)
    | (?P<raw_string>b?r(?P<hashes>\#*)")
    | (?P<string>b?"(?:\\.|[^"\\])*")
    | (?P<char>b?'(?:\\u\{[0-9A-Fa-f]+\}|\\.|[^'\\])')
    | (?P<lifetime>'[A-Za-z_]\w*)
    | (?P<ident>r\#[A-Za-z_]\w*|[A-Za-z_]\w*)
    | (?P<number>\d\w*(?:\.\d\w*)?)
    | (?P<punct>::|=>|->|\|\||&&|\.\.=?|[^\w\s])
    """,
    re.VERBOSE | re.DOTALL,
)
SINGLE_LETTER = re.compile(r"[A-Za-z]|[A-UW-Za-uw-z]\d")
FOR_PATTERN_TOKENS = 20
PROSE_WORDS = 4
KEY_WORDS = frozenset({"ctrl", "key", "dash"})
SERDE_DERIVES = frozenset({"Serialize", "Deserialize"})
OFF_WIRE_ATTRIBUTES = frozenset({"rename", "skip", "flatten", "other"})
CAMEL_WORD = re.compile(r"[A-Z]+\d*(?![a-z])|[A-Z]?[a-z]+\d*|\d+")


@dataclass(frozen=True, slots=True)
class Token:
    text: str
    line: int
    is_ident: bool


@dataclass(frozen=True, slots=True)
class WireNames:
    is_enum: bool
    fields: bool
    variants: bool


@dataclass(frozen=True, slots=True)
class Finding:
    path: str
    line: int
    name: str
    word: str

    def render(self) -> str:
        if self.word == self.name:
            reason = f"'{self.name}' is abbreviated"
        else:
            reason = f"'{self.word}' in '{self.name}' is abbreviated"
        return f"{self.path}:{self.line}: {reason}; spell it out (GEN-8)"


def skip_block_comment(source: str, start: int) -> int:
    depth = 0
    position = start
    while position < len(source):
        if source.startswith("/*", position):
            depth += 1
            position += 2
        elif source.startswith("*/", position):
            depth -= 1
            position += 2
            if depth == 0:
                return position
        else:
            position += 1
    return position


def tokenize(source: str) -> list[Token]:
    tokens: list[Token] = []
    position = 0
    line = 1
    while position < len(source):
        match = TOKEN.match(source, position)
        if match is None:
            line += source[position] == "\n"
            position += 1
            continue
        kind = match.lastgroup
        end = match.end()
        if kind == "block_comment":
            end = skip_block_comment(source, position)
        elif kind == "raw_string":
            closing = '"' + match.group("hashes")
            found = source.find(closing, end)
            end = len(source) if found < 0 else found + len(closing)
        elif kind == "ident":
            tokens.append(Token(match.group(), line, is_ident=True))
        elif kind == "punct":
            tokens.append(Token(match.group(), line, is_ident=False))
        line += source.count("\n", position, end)
        position = end
    return tokens


def name_words(name: str) -> list[str]:
    words: list[str] = []
    for part in name.removeprefix("r#").split("_"):
        words.extend(word.lower() for word in CAMEL_WORD.findall(part))
    return words


def abbreviated_word(name: str) -> str | None:
    words = name_words(name)
    for position, word in enumerate(words):
        previous = words[position - 1] if position > 0 else ""
        if word == "out" and previous:
            continue
        if word == "a" and len(words) >= PROSE_WORDS and position < len(words) - 1:
            continue
        if SINGLE_LETTER.fullmatch(word) and previous in KEY_WORDS:
            continue
        if word in ABBREVIATIONS or SINGLE_LETTER.fullmatch(word):
            return word
    return None


class Scanner:
    def __init__(self, tokens: list[Token]) -> None:
        self.tokens = tokens
        self.declared: list[Token] = []

    def text(self, index: int) -> str:
        return self.tokens[index].text if 0 <= index < len(self.tokens) else ""

    def is_binding(self, index: int) -> bool:
        token = self.tokens[index]
        if not token.is_ident or token.text in PATTERN_WORDS or token.text[0].isupper():
            return False
        if self.text(index + 1) in {"(", "{", "::", "!"}:
            return False
        return self.text(index - 1) not in {"::", ".", "'", "$", "<"}

    def collect_pattern(self, start: int, stops: frozenset[str]) -> int:
        depth = 0
        index = start
        while index < len(self.tokens):
            text = self.text(index)
            if depth == 0 and text in stops:
                return index
            if text in {"(", "[", "{"}:
                depth += 1
            elif text in {")", "]", "}"}:
                if depth == 0:
                    return index
                depth -= 1
            if self.is_binding(index) and not (depth > 0 and self.text(index + 1) == ":"):
                self.declared.append(self.tokens[index])
            index += 1
        return index

    def collect_parameters(self, start: int) -> None:
        depth = 0
        expects_pattern = True
        for index in range(start, len(self.tokens)):
            text = self.text(index)
            if text in {"(", "[", "{", "<"}:
                depth += 1
            elif text in {")", "]", "}", ">"}:
                depth -= 1
                if depth == 0:
                    return
            elif depth == 1 and text == ",":
                expects_pattern = True
            elif depth == 1 and text == ":":
                expects_pattern = False
            elif expects_pattern and depth >= 1 and self.is_binding(index) and text != "self":
                self.declared.append(self.tokens[index])

    def collect_members(self, start: int, wire: WireNames) -> None:
        depth = 0
        attributes: set[str] = set()
        index = start
        while index < len(self.tokens):
            text = self.text(index)
            if text == "#" and self.text(index + 1) == "[":
                end = self.closing(index + 1)
                if self.text(index + 2) == "serde":
                    attributes.update(self.text(position) for position in range(index + 3, end))
                index = end + 1
                continue
            if text in {"{", "(", "["}:
                depth += 1
            elif text in {"}", ")", "]"}:
                depth -= 1
                if depth == 0:
                    return
            elif text == ",":
                attributes.clear()
            elif self.is_field(index) or (wire.is_enum and depth == 1 and self.is_variant(index)):
                on_wire = wire.variants if self.text(index + 1) != ":" else wire.fields
                if not on_wire or not attributes.isdisjoint(OFF_WIRE_ATTRIBUTES):
                    self.declared.append(self.tokens[index])
                attributes.clear()
            index += 1

    def is_field(self, index: int) -> bool:
        return (
            self.tokens[index].is_ident
            and self.text(index + 1) == ":"
            and self.text(index - 1) in {"{", ",", ")", "]", "pub", "("}
        )

    def is_variant(self, index: int) -> bool:
        return (
            self.tokens[index].is_ident
            and self.text(index - 1) in {"{", ",", "]"}
            and self.text(index + 1) in {",", "(", "{", "=", "}"}
        )

    def closing(self, start: int) -> int:
        depth = 0
        for index in range(start, len(self.tokens)):
            if self.text(index) == "[":
                depth += 1
            elif self.text(index) == "]":
                depth -= 1
                if depth == 0:
                    return index
        return len(self.tokens)

    def collect_closure(self, start: int) -> None:
        expects_pattern = True
        for index in range(start + 1, min(start + 40, len(self.tokens))):
            text = self.text(index)
            if text == "|":
                return
            if text == ",":
                expects_pattern = True
            elif text == ":":
                expects_pattern = False
            elif expects_pattern and self.is_binding(index):
                self.declared.append(self.tokens[index])

    def collect_arm(self, arrow: int) -> None:
        depth = 0
        index = arrow - 1
        while index >= 0:
            text = self.text(index)
            if text in {")", "]", "}"}:
                depth += 1
            elif text in {"(", "[", "{"}:
                if depth == 0:
                    break
                depth -= 1
            elif depth == 0 and text in {",", ";", "=>"}:
                break
            index -= 1
        end = arrow
        for position in range(index + 1, arrow):
            if self.text(position) == "if":
                end = position
                break
        for position in range(index + 1, end):
            if self.is_binding(position) and self.text(position + 1) != ":":
                self.declared.append(self.tokens[position])

    def wire_names(self, keyword: int) -> WireNames:
        attributes: set[str] = set()
        index = keyword - 1
        while index >= 0 and self.text(index) not in {";", "}", "{"}:
            attributes.add(self.text(index))
            index -= 1
        is_serialized = not attributes.isdisjoint(SERDE_DERIVES)
        return WireNames(
            is_enum=self.text(keyword) == "enum",
            fields=is_serialized and "transparent" not in attributes,
            variants=is_serialized and "untagged" not in attributes,
        )

    def block_end(self, start: int) -> int:
        depth = 0
        for index in range(start, len(self.tokens)):
            if self.text(index) == "{":
                depth += 1
            elif self.text(index) == "}":
                depth -= 1
                if depth == 0:
                    return index
        return len(self.tokens)

    def scan(self) -> list[Token]:
        skip_until = -1
        for index, token in enumerate(self.tokens):
            text = token.text
            if index <= skip_until:
                continue
            if text == "extern" and self.text(index + 1) == "{":
                skip_until = self.block_end(index + 1)
                continue
            if token.is_ident:
                self.scan_keyword(index)
            elif text == "=>":
                self.collect_arm(index)
            elif text == "|" and self.text(index - 1) in CLOSURE_OPENERS:
                self.collect_closure(index)
        return self.declared

    def scan_keyword(self, index: int) -> None:
        text = self.text(index)
        names_item = index + 1 < len(self.tokens) and self.tokens[index + 1].is_ident
        if text == "use":
            self.collect_aliases(index)
        elif text == "let":
            self.collect_pattern(index + 1, frozenset({"=", ";", ":", "else"}))
        elif text == "for" and self.text(index - 1) not in {"impl", ">"} and self.text(index + 1) != "<":
            self.collect_for(index)
        elif text == "fn" and names_item:
            self.declared.append(self.tokens[index + 1])
            self.collect_fn(index + 2)
        elif text in DECLARING_KEYWORDS and names_item and self.text(index - 1) != "*":
            self.declared.append(self.tokens[index + 1])
            if text in {"struct", "enum", "union"}:
                self.collect_body(index + 2, self.wire_names(index))

    def collect_aliases(self, start: int) -> None:
        index = start + 1
        while index < len(self.tokens) and self.text(index) != ";":
            if self.text(index - 1) == "as" and self.tokens[index].is_ident and self.text(index) != "_":
                self.declared.append(self.tokens[index])
            index += 1

    def collect_for(self, index: int) -> None:
        end = index + 1
        while end < len(self.tokens) and end - index < FOR_PATTERN_TOKENS and self.text(end) not in {"in", "{"}:
            end += 1
        if self.text(end) == "in":
            self.collect_pattern(index + 1, frozenset({"in"}))

    def collect_fn(self, start: int) -> None:
        index = start
        depth = 0
        while index < len(self.tokens):
            text = self.text(index)
            if text == "<":
                depth += 1
            elif text == ">":
                depth -= 1
            elif text == "(" and depth == 0:
                self.collect_parameters(index)
                return
            index += 1

    def collect_body(self, start: int, wire: WireNames) -> None:
        for index in range(start, len(self.tokens)):
            text = self.text(index)
            if text in {"{", "("}:
                self.collect_members(index, wire)
                return
            if text == ";":
                return


def check_file(root: Path, path: str) -> list[Finding]:
    source = (root / path).read_text(encoding="utf-8-sig")
    findings: list[Finding] = []
    seen: set[tuple[int, str]] = set()
    for token in Scanner(tokenize(source)).scan():
        word = abbreviated_word(token.text)
        key = (token.line, token.text)
        if word is not None and key not in seen:
            seen.add(key)
            findings.append(Finding(path, token.line, token.text, word))
    return findings


def rust_files(root: Path) -> list[str]:
    git = shutil.which("git")
    if git is None:
        message = "git isn't on PATH"
        raise OSError(message)
    listed = subprocess.run(
        [git, "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "*.rs"],
        cwd=root,
        capture_output=True,
        check=True,
        timeout=60,
        creationflags=subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0,
    )
    vendored = ("vendor/", "third_party/")
    names = listed.stdout.decode("utf-8").split("\0")
    return sorted(name for name in names if name and not name.startswith(vendored) and (root / name).is_file())


def main() -> int:
    parser = argparse.ArgumentParser(description="Report abbreviated names declared in Rust code (GEN-8).")
    parser.add_argument("--root", default=".", help="repository root")
    parser.add_argument("paths", nargs="*", help="files to check instead of every tracked .rs file")
    args = parser.parse_args()
    root = Path(str(args.root)).resolve()
    try:
        paths = list(args.paths) or rust_files(root)
        findings = [finding for path in paths for finding in check_file(root, path)]
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired, OSError, UnicodeDecodeError) as error:
        sys.stderr.write(f"can't check the Rust files in {root}: {error}\n")
        return 2
    for finding in findings:
        sys.stdout.write(finding.render() + "\n")
    if findings:
        sys.stdout.write(f"{len(findings)} abbreviated names\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
