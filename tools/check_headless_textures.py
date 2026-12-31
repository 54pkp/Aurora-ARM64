#!/usr/bin/env python3
"""Conservative left-shift check for abandoned egui FullOutput texture deltas and Context write-lock reentry.

No Rust build, dependencies or network. Scan project Rust sources/tests (not
vendor/target); --base compares exact commit to working tree, allowing existing
debt but not additional occurrences; --changed-only (with --base) skips files
whose bytes match --base before scanning. This is a lexical ownership heuristic,
not a Rust type checker or proof that a called consumer implements an atlas.
Exit 0 clean, 1 violations, 2 malformed/empty/incomplete scan.
"""
from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys

PRODUCERS = {"run_ui", "end_pass"}
# Pinned egui 0.37.0: even the input/graphics/output reader callbacks
# borrow through Context::write. data/memory/options readers do not.
CONTEXT_WRITERS = {"data_mut", "memory_mut", "input", "input_mut", "output", "output_mut", "graphics", "graphics_mut"}
CONTEXT_READERS = {"data", "memory", "options"}
CONTEXT_GETTERS = {"viewport_id", "cumulative_frame_nr", "cumulative_pass_nr"}
HINT = re.compile(r"\b(?:run_ui|end_pass|textures_delta|drop_without_applying_deltas|FrameTextures|TexturesDelta|FullOutput|finish_frame|forget|viewport_id|cumulative_frame_nr|cumulative_pass_nr)\b")
DISCARD_CALLS = {"drop", "mem::forget"}
PRE_FINISH_PANIC_MACROS = {
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "panic",
    "unreachable",
    "unimplemented",
    "todo",
}
PRE_FINISH_UNWRAP_METHODS = {"unwrap", "expect", "unwrap_err", "expect_err"}
CLOSURE_PREV = {"(", "[", "{", ",", ";", "=", "=>", ":", "return", "break", "yield", "move", "async", "&", "mut"}
NON_TRY_PREV = {"dyn", "where", "impl", "for", "as", "return", "let", "mut", "ref", "in", "if", "else", "match", "while", "loop"}
FRAME_TYPES = {"FullOutput", "TexturesDelta"}
TOKEN = re.compile(r"(?:[^\W\d]\w*|\d[\w.]*)|::|=>|->|==|!=|<=|>=|&&|\|\||[^\s]", re.UNICODE)
RAW = re.compile(r"(?:br|cr|r)(?P<hash>#{0,255})\"")
IDENT = re.compile(r"[^\W\d]\w*", re.UNICODE)
OPEN = {"(": ")", "[": "]", "{": "}"}
CLOSE = {v: k for k, v in OPEN.items()}
EXCLUDED = {"target", "vendor", ".git", "node_modules", "__pycache__"}
ROOTS = {"apps", "crates", "tools"}
SOURCE_DIRS = {"src", "tests", "examples", "benches"}

REASONS = {
    "context-write-reentry": "same egui Context is read inside its write-lock callback; capture the current viewport/frame/pass before entering the writer",
    "finish-frame-reentry": "finish_frame reenters data_mut on the same egui Context already locked by an enclosing callback; finish the frame outside the callback",
    "wrong-context-finish": "finish_frame receives a different egui Context than the one that produced this frame; pass the producing Context or its clone",
    "mixed-frame-cache": "same egui Context is consumed by independent texture caches (or one cache is shared across distinct Contexts); keep one cache per Context",
    "unconsumed-clone": "FullOutput/TexturesDelta is cloned before the original frame is consumed, leaving an unconsumed texture delta",
    "unguarded-frame-path": "one reachable arm can leave the frame without a texture consumer; finish it on both paths or before branching",
    "panic-before-finish": "may panic or exit before FullOutput's TexturesDelta is guarded (epaint Drop double-panics and aborts); finish the frame first or move raw texture assertions into with_frame",
    "synthetic-delta-clear": "test clears a locally populated TexturesDelta without consumption; use the shared FrameTextures guard",
    "synthetic-delta-escape": "test may unwind or exit with locally queued texture commands; guard them before the assertion or early exit",
    "private-delta-clear": "borrowed TexturesDelta is cleared without any evident data consumption; preserve the real decode/upload or use the shared guard",
    "manual-test-delta": "test manually extracts both set and free instead of using the shared persistent FrameTextures consumer; keep pixel sampling in with_frame",
    "bare-clear": "textures_delta.clear() discards texture updates/releases; finish the frame or retain the real sampler",
    "discarded-call": "FullOutput returned by run_ui/end_pass is discarded",
    "explicit-discard": "FullOutput/TexturesDelta is explicitly discarded (drop, mem::forget or wildcard)",
    "loop-cache-reset": "a loop recreates the cache for an outer Context's frames; keep the cache with its Context",
    "misplaced-frame-cache": "FrameTextures is local to the caller; the consuming helper has no binding for this receiver",
    "temporary-frame-cache": "temporary FrameTextures::default() loses resident textures; retain a cache for the Context",
    "direct-field": "only a field of a fresh FullOutput is taken; texture delta is lost",
    "unconsumed-output": "bound FullOutput reaches overwrite/scope end without an evident texture consumer or transfer",
    "shapes-only": "shapes are used but no texture consumer or whole-output transfer is evident",
}


@dataclass(frozen=True)
class Token:
    text: str
    line: int


@dataclass(frozen=True)
class Finding:
    path: str
    line: int
    code: str
    signature: str
    detail: str = ""

    def key(self) -> tuple[str, str]:
        return self.code, self.signature


def tokenize(src: str) -> list[Token]:
    """Preserve token order and line; skip nested comments and all literal bodies."""
    tokens: list[Token] = []
    i, line, n = 0, 1, len(src)

    def skip(end: int) -> None:
        nonlocal i, line
        line += src.count("\n", i, end)
        i = end

    while i < n:
        ch = src[i]
        if ch.isspace():
            if ch == "\n":
                line += 1
            i += 1
            continue
        if src.startswith("//", i):
            end = src.find("\n", i + 2)
            skip(n if end < 0 else end)
            continue
        if src.startswith("/*", i):
            depth, j = 1, i + 2
            while depth:
                left, right = src.find("/*", j), src.find("*/", j)
                if right < 0:
                    raise ValueError(f"line {line}: unterminated block comment")
                if left >= 0 and left < right:
                    depth, j = depth + 1, left + 2
                else:
                    depth, j = depth - 1, right + 2
            skip(j)
            continue
        raw = RAW.match(src, i)
        if raw:
            endmark = '"' + raw["hash"]
            end = src.find(endmark, raw.end())
            if end < 0:
                raise ValueError(f"line {line}: unterminated raw string")
            tokens.append(Token("<literal>", line))
            skip(end + len(endmark))
            continue
        # Normal and byte/C strings. A Rust lifetime is not a character literal.
        q = i + 1 if ch in "bc" and i + 1 < n and src[i + 1] in "\"'" else i
        if src[q] == '"':
            j = q + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            if j >= n:
                raise ValueError(f"line {line}: unterminated string")
            tokens.append(Token("<literal>", line))
            skip(j + 1)
            continue
        if src[q] == "'":
            j = q + 1
            if j < n and src[j] == "\\":
                j += 2
                if src[j - 1 : j] == "u" and j < n and src[j] == "{":
                    k = src.find("}", j + 1)
                    j = k + 1 if k >= 0 else n
                elif src[j - 1 : j] == "x":
                    j += 2
            else:
                j += 1
            if j < n and src[j] == "'":
                tokens.append(Token("<literal>", line))
                skip(j + 1)
                continue
        m = TOKEN.match(src, i)
        if not m:
            raise ValueError(f"line {line}: cannot tokenize")
        tokens.append(Token(m.group(), line))
        i = m.end()
    return tokens


class Syntax:
    def __init__(self, tokens: list[Token]):
        self.tokens = tokens
        self.t = [t.text for t in tokens]
        self.pair: dict[int, int] = {}
        self.parent: list[int] = []
        self.function: list[str] = []
        self.frame_count = 0
        stack: list[int] = []
        names: list[str] = []
        pending_fn = ""
        for i, word in enumerate(self.t):
            self.parent.append(stack[-1] if stack else -1)
            self.function.append(next((name for name in reversed(names) if name), ""))
            if word == "fn" and i + 1 < len(self.t) and IDENT.fullmatch(self.t[i + 1]):
                pending_fn = self.t[i + 1]
            if word in OPEN:
                stack.append(i)
                names.append(pending_fn if word == "{" else "")
                if word == "{":
                    pending_fn = ""
            elif word in CLOSE:
                if not stack or self.t[stack[-1]] != CLOSE[word]:
                    raise ValueError(f"line {tokens[i].line}: mismatched delimiter")
                op = stack.pop()
                names.pop()
                self.pair[op], self.pair[i] = i, op
            elif word == ";" and not stack:
                pending_fn = ""
        if stack:
            raise ValueError(f"line {tokens[stack[-1]].line}: unclosed delimiter")

        # A closure directly bound to a local that is never mentioned again
        # cannot run. Do not infer whether a called, passed or returned closure
        # executes (e.g. catch_unwind or a drop guard can run it).
        self.unused_closures: dict[int, int] = {}
        for bar, token in enumerate(self.t):
            if token not in {"|", "||"}:
                continue
            eq = bar - 1 - int(self.at(bar - 1) == "move")
            binding = eq - 1
            if self.at(eq) != "=" or not self.declaration(binding) or not IDENT.fullmatch(self.at(binding)):
                continue
            limit = self.scope_end(bar)
            end = self._skip_closure(bar, limit)
            if end is not None and self.at(end) == ";":
                name = self.at(binding)
                if name == "_" or name not in self.t[end + 1:limit]:
                    self.unused_closures[bar] = end

    def at(self, i: int) -> str:
        return self.t[i] if 0 <= i < len(self.t) else ""

    def seq(self, i: int, *words: str) -> bool:
        return i >= 0 and self.t[i:i + len(words)] == list(words)

    def scope_end(self, i: int) -> int:
        parent = self.parent[i]
        return self.pair[parent] if parent >= 0 else len(self.t)

    def ancestors(self, i: int):
        while self.parent[i] >= 0:
            i = self.parent[i]
            yield i

    def statement_start(self, i: int) -> int:
        # Skip balanced preceding call/struct/index expressions. A previous
        # closed brace as a statement is a boundary (conservative for chains).
        scope = self.parent[i]
        j = i - 1
        while j > scope:
            word = self.at(j)
            if word in {";", "=>", ","} and self.parent[j] == scope:
                return j + 1
            if word in CLOSE:
                if word == "}" and self.parent[self.pair[j]] == scope:
                    return j + 1
                j = self.pair[j] - 1
            else:
                j -= 1
        return scope + 1

    def call_parens(self, i: int) -> tuple[str, int, int] | None:
        # Nearest actual call (name, open_paren, close_paren), not an inner brace.
        for op in self.ancestors(i):
            if self.at(op) == "(":
                name = self.at(op - 2) + "!" if self.at(op - 1) == "!" else self.at(op - 1)
                if self.mem_forget(op):
                    name = "mem::forget"
                return name, op, self.pair[op]
            if self.at(op) == "{":
                break
        return None

    def mem_forget(self, op: int) -> bool:
        """Exact qualified mem::forget(...), including an optional turbofish.

        Do not classify an unrelated function or method named forget as a
        discard. This is lexical, not import/alias or Rust type resolution.
        """
        if self.at(op) != "(":
            return False
        end = op - 1
        if self.at(end) == ">":
            depth = 1
            end -= 1
            while end >= 0 and depth:
                depth += int(self.at(end) == ">") - int(self.at(end) == "<")
                if depth:
                    end -= 1
            if depth or not self.seq(end - 2, "forget", "::", "<"):
                return False
            end -= 2
        return self.seq(end - 2, "mem", "::", "forget")

    def simple_path(self, words: list[str]) -> bool:
        if words[:1] == ["::"]:
            words = words[1:]
        return bool(words) and all(
            bool(IDENT.fullmatch(word)) if i % 2 == 0 else word == "::"
            for i, word in enumerate(words)
        ) and len(words) % 2 == 1

    def typed_frame(self, name: str, op: int) -> bool:
        # Only a directly annotated owned local or function parameter with an
        # exact type path counts. Unknown aliases, references, generics, and
        # shadowed locals are not guessed to be frame owners.
        scopes = set(self.ancestors(op))
        for j in range(op - 1, -1, -1):
            if self.at(j) != name or self.parent[j] not in scopes or not self.declaration(j):
                continue
            if self.at(j + 1) != ":":
                return False  # nearest local shadows an older typed binding
            end = j + 2
            while self.at(end) not in {"", "=", ";", ",", "<"}:
                end += 1
            words = self.t[j + 2:end]
            return self.simple_path(words) and words[-1] in FRAME_TYPES and self.at(end) != "<"
        # Simple named function parameter; resolve the containing function's
        # signature, not a name in an unrelated function or enclosing call.
        fn = self.function[op]
        if fn:
            for j in range(op - 1, -1, -1):
                if not self.seq(j, "fn", fn):
                    continue
                arg = next((k for k in range(j + 2, op) if self.at(k) in {"(", "{"}), -1)
                if arg < 0 or self.at(arg) != "(":
                    continue
                end = self.pair[arg]
                body = next((k for k in range(end + 1, op) if self.at(k) == "{"), -1)
                if body not in scopes:
                    continue
                for k in range(arg + 1, end):
                    if self.parent[k] == arg and self.seq(k, name, ":"):
                        stop = k + 2
                        while stop < end and self.at(stop) not in {",", "<"}:
                            stop += 1
                        words = self.t[k + 2:stop]
                        return self.simple_path(words) and words[-1] in FRAME_TYPES and self.at(stop) != "<"
                break
        return False

    def obvious_forget(self, op: int) -> bool:
        """Additional exact owning frame clues where no producer is in scope."""
        close = self.pair[op]
        words = self.t[op + 1:close]
        if words[-1:] == [","]:
            words = words[:-1]
        if not words:
            return False
        # Exact owned type turbofish is an explicit type witness.
        if self.at(op - 1) == ">":
            lt = op - 2
            while lt >= 0 and (IDENT.fullmatch(self.at(lt)) or self.at(lt) == "::"):
                lt -= 1
            if self.at(lt) == "<" and self.simple_path(self.t[lt + 1:op - 1]) and self.at(op - 2) in FRAME_TYPES:
                return True
        if len(words) == 1 and IDENT.fullmatch(words[0]):
            return self.typed_frame(words[0], op)
        if words[-2:] == [".", "textures_delta"] and all(
            bool(IDENT.fullmatch(word)) if i % 2 == 0 else word == "."
            for i, word in enumerate(words)
        ):
            return True
        # Direct explicitly named struct values or associated constructors.
        for i, word in enumerate(words):
            if word in FRAME_TYPES and self.simple_path(words[:i + 1]):
                tail = words[i + 1:]
                return tail[:1] == ["{"] or (
                    len(tail) >= 4 and tail[0] == "::" and bool(IDENT.fullmatch(tail[1])) and tail[2] == "("
                    and self.pair.get(op + 1 + i + 3) == op + len(words)
                )
        return False

    def call_name(self, i: int) -> str:
        parens = self.call_parens(i)
        return parens[0] if parens is not None else ""

    def taken_value_consumed(self, alias: str, start: int, end: int) -> tuple[bool, int | None]:
        scope = self.parent[start]
        limit = self.scope_end(start)
        dropped = None
        shadow_end = -1
        for j in range(end, limit):
            if j < shadow_end or self.at(j) != alias or self.at(j - 1) in {".", "::"}:
                continue
            if self.declaration(j):
                if self.parent[j] == scope:
                    break
                shadow_end = self.scope_end(j)
                continue
            if self.at(j + 1) == "=" and self.parent[j] == scope:
                break
            if self.wildcard(j) or self.call_name(j) in DISCARD_CALLS:
                dropped = j
                continue
            if (self.seq(j + 1, ".", "clear", "(")
                or self.seq(j + 1, ".", "drop_without_applying_deltas", "(")
                or (self.at(j + 1) == "." and self.at(j + 2) in {"set", "free"}
                    and self.seq(j + 3, ".", "clear", "("))):
                dropped = j
                continue
            if (self.at(j + 1) == "." and self.at(j + 2) in {"is_empty", "len"}
                or (self.at(j + 1) == "." and self.at(j + 2) in {"set", "free"}
                    and self.at(j + 3) == "." and self.at(j + 4) in {"is_empty", "len"})):
                continue
            return True, None
        return False, dropped

    def take_result_consumed(self, op: int, close: int) -> tuple[bool, int | None]:
        """Return (consumed, discard position) for a mem::take/replace call."""
        if self.call_name(op) in DISCARD_CALLS:
            return False, op
        if (self.seq(close + 1, ".", "clear", "(")
            or self.seq(close + 1, ".", "drop_without_applying_deltas", "(")
            or (self.at(close + 1) == "." and self.at(close + 2) in {"set", "free"}
                and self.seq(close + 3, ".", "clear", "("))):
            return False, op
        if self.at(close + 1) != ";":
            return True, None
        lhs = self.binding(op)
        if lhs:
            alias, _ = lhs
            if alias == "_":
                return False, op
            return self.taken_value_consumed(alias, op, close + 2)
        stmt_start = self.statement_start(op)
        if not any(x in {"let", "=", "return", "break", "yield"} for x in self.t[stmt_start:op]):
            return False, op
        return True, None

    def declaration(self, pos: int) -> bool:
        return self.at(pos - 1) == "let" or self.seq(pos - 2, "let", "mut")

    def wildcard(self, pos: int) -> bool:
        # let _ = out, let _ = out.textures_delta; not an unused named binding
        return self.seq(pos - 3, "let", "_", "=") or self.seq(pos - 4, "let", "_", "=", "&")

    def binding(self, i: int) -> tuple[str, int] | None:
        start = self.statement_start(i)
        # Only direct local assignments. Compound expressions / pattern
        # destructures are deliberately not presented as high confidence.
        eqs = [j for j in range(start, i) if self.at(j) == "=" and self.parent[j] == self.parent[i]]
        if len(eqs) != 1:
            return None
        eq = eqs[0]
        lhs = self.t[start:eq]
        if lhs and lhs[0] == "let":
            lhs = lhs[1:]
            if lhs and lhs[0] == "mut":
                lhs = lhs[1:]
            if not lhs or not IDENT.fullmatch(lhs[0]) or (len(lhs) > 1 and lhs[1] != ":"):
                return None
            name = lhs[0]
        elif len(lhs) == 1 and IDENT.fullmatch(lhs[0]):
            name = lhs[0]
        else:
            return None
        # The expression before the producer must be its receiver, not a
        # branch or an operator combining unrelated expressions.
        if eq + 1 >= i or any(v in {"return", "if", "match", "=>", "?", "&&", "||", "+", "-", "*", "/", "&"}
                              for v in self.t[eq + 1:i]):
            return None
        return name, start

    def evidence(self, start: int, end: int, code: str, path: str, line_at: int | None = None) -> Finding:
        # Location-independent, per-function token identity. Counter
        # comparison retains multiplicity (two identical discarded frames
        # still introduce one new violation). String contents intentionally
        # excluded by the lexer.
        signature = hashlib.sha256(
            ("\0".join([self.function[start], *self.t[start:end]])).encode("utf-8")
        ).hexdigest()
        return Finding(path, self.tokens[line_at if line_at is not None else start].line, code, signature)

    def _record_unconsumed_clone(
        self,
        expr_start: int,
        bind_anchor: int,
        expr_close: int,
        is_delta: bool,
        path: str,
        depth: int,
        clone_findings: list[Finding],
        reported_forgets: set[int] | None,
        seen_clones: set[int],
    ) -> None:
        if expr_start in seen_clones or any(
            self.at(a - 1) == "!" or self.at(a - 2) == "!" for a in self.ancestors(expr_start)
        ):
            return
        seen_clones.add(expr_start)

        def note_forget(pos: int) -> None:
            if reported_forgets is not None:
                c = self.call_parens(pos)
                if c is not None and c[0] == "mem::forget":
                    reported_forgets.add(c[1])

        # Direct field extraction from a cloned FullOutput drops the cloned delta.
        if not is_delta and self.at(expr_close + 1) == ".":
            field = self.at(expr_close + 2)
            if field in {"shapes", "platform_output", "pixels_per_point", "viewport_output"}:
                start = self.statement_start(expr_start)
                clone_findings.append(self.evidence(start, expr_close + 3, "unconsumed-clone", path, expr_start))
            return
        # Direct clear on a cloned TexturesDelta.
        if is_delta and (
            self.seq(expr_close + 1, ".", "clear", "(")
            or (
                self.at(expr_close + 1) == "."
                and self.at(expr_close + 2) in {"set", "free"}
                and self.seq(expr_close + 3, ".", "clear", "(")
            )
        ):
            start = self.statement_start(expr_start)
            clone_findings.append(self.evidence(start, expr_close + 1, "unconsumed-clone", path, expr_start))
            return
        # Explicit discard of the clone expression: drop(f.clone()) / mem::forget(...)
        outer_call = self.call_parens(expr_start)
        if outer_call is not None and outer_call[0] in DISCARD_CALLS and self.at(expr_close + 1) in {")", ","}:
            start = self.statement_start(outer_call[1])
            clone_findings.append(self.evidence(start, outer_call[2] + 1, "unconsumed-clone", path, expr_start))
            note_forget(expr_start)
            return
        if self.at(expr_close + 1) != ";":
            return  # Transferred into a call, return, tail expression, or container.
        lhs = self.binding(bind_anchor)
        if lhs is not None:
            alias, beginning = lhs
            if alias == "_":
                clone_findings.append(self.evidence(beginning, expr_close + 1, "unconsumed-clone", path, expr_start))
                return
            if is_delta:
                used, dropped = self.taken_value_consumed(alias, expr_start, expr_close + 2)
                if not used:
                    if dropped is not None and self.seq(dropped + 1, ".", "drop_without_applying_deltas", "("):
                        return  # Already reported as explicit-discard.
                    clone_findings.append(self.evidence(beginning, expr_close + 1, "unconsumed-clone", path, expr_start))
                    if dropped is not None:
                        note_forget(dropped)
            elif depth < 16:
                c_handled, _, c_cleared, c_dropped = self.local_usage(
                    alias, expr_start, expr_close + 2, depth + 1,
                    clone_findings=clone_findings, path=path,
                    reported_forgets=reported_forgets, seen_clones=seen_clones,
                )
                if not c_handled and not c_cleared:
                    clone_findings.append(self.evidence(beginning, expr_close + 1, "unconsumed-clone", path, expr_start))
                    if c_dropped is not None:
                        note_forget(c_dropped)
            return
        stmt_start = self.statement_start(expr_start)
        if stmt_start == expr_start and self.at(self.parent[expr_start]) == "{":
            clone_findings.append(self.evidence(stmt_start, expr_close + 1, "unconsumed-clone", path, expr_start))

    def _qualified_clone_call(self, i: int, is_delta: bool) -> tuple[int, int, int] | None:
        """Match Clone::clone(&name) / FullOutput::clone(&name) / TexturesDelta::clone(&name.textures_delta)."""
        if self.at(i - 1) != "&":
            return None
        parens = self.call_parens(i)
        if parens is None or parens[0] != "clone":
            return None
        _, op, close = parens
        if op + 1 != i - 1:
            return None
        if is_delta:
            if not (self.seq(i + 1, ".", "textures_delta") and close == i + 3):
                return None
            allowed = {"Clone", "TexturesDelta"}
        else:
            if close != i + 1:
                return None
            allowed = {"Clone", "FullOutput"}
        if not self.seq(op - 3, "::", "clone") and not (op >= 3 and self.at(op - 1) == "clone" and self.at(op - 2) == "::"):
            return None
        type_tok = op - 3
        if self.at(type_tok) not in allowed:
            return None
        path_start = type_tok
        while path_start >= 2 and self.at(path_start - 1) == "::" and IDENT.fullmatch(self.at(path_start - 2)):
            path_start -= 2
        if path_start >= 1 and self.at(path_start - 1) == "::":
            path_start -= 1
        return path_start, op, close

    def local_usage(
        self,
        name: str,
        start: int,
        end: int,
        depth: int = 0,
        *,
        clone_findings: list[Finding] | None = None,
        path: str = "",
        reported_forgets: set[int] | None = None,
        seen_clones: set[int] | None = None,
        omit_arm: int = -1,
    ) -> tuple[bool, bool, bool, int | None]:
        """Return (consumer/transfer, shapes, bare-clear, explicit-drop position).

        Follow the local until overwrite or its lexical scope ends. Unknown
        whole-value handoffs and mutable borrows of the delta are treated as
        transfer/consumer candidates (the callee is not type-checked here).
        """
        scope = self.parent[start]
        limit = self.scope_end(start)
        handled = shapes = cleared = False
        dropped: int | None = None
        parts: set[str] = set()
        shadow_end = -1
        if seen_clones is None:
            seen_clones = set()
        for i in range(end, limit):
            if i < shadow_end:
                continue
            if i == omit_arm or i in self.unused_closures:
                shadow_end = self.pair[i] + 1 if i == omit_arm else self.unused_closures[i]
                continue
            if self.at(i) != name or self.at(i - 1) in {".", "::"}:
                continue
            if self.declaration(i):
                if self.parent[i] == scope:
                    break
                shadow_end = self.scope_end(i)
                continue
            if self.at(i + 1) == "=" and self.parent[i] == scope:
                break
            # Cloning FullOutput or TexturesDelta before the original frame has
            # been consumed creates an independent unconsumed command list.
            if self.seq(i + 1, ".", "textures_delta", ".", "clone", "(", ")"):
                if clone_findings is not None and not handled and not cleared and dropped is None:
                    self._record_unconsumed_clone(
                        i, i + 1, i + 6, True, path, depth, clone_findings, reported_forgets, seen_clones
                    )
                continue
            if self.seq(i + 1, ".", "clone", "(", ")"):
                if clone_findings is not None and not handled and not cleared and dropped is None:
                    self._record_unconsumed_clone(
                        i, i + 1, i + 4, False, path, depth, clone_findings, reported_forgets, seen_clones
                    )
                continue
            if clone_findings is not None and self.at(i - 1) == "&":
                q_delta = self._qualified_clone_call(i, True)
                if q_delta is not None:
                    if not handled and not cleared and dropped is None:
                        self._record_unconsumed_clone(
                            q_delta[0], q_delta[1], q_delta[2], True, path, depth,
                            clone_findings, reported_forgets, seen_clones,
                        )
                    continue
                q_full = self._qualified_clone_call(i, False)
                if q_full is not None:
                    if not handled and not cleared and dropped is None:
                        self._record_unconsumed_clone(
                            q_full[0], q_full[1], q_full[2], False, path, depth,
                            clone_findings, reported_forgets, seen_clones,
                        )
                    continue
            call = self.call_name(i)
            if self.wildcard(i) or call in DISCARD_CALLS:
                if not handled:
                    dropped = i
                continue
            if self.seq(i + 1, ".", "drop_without_applying_deltas", "("):
                cleared = True  # independently reported by exact method name
                continue
            if self.seq(i + 1, ".", "textures_delta"):
                if self.seq(i + 3, ".", "clear", "(") or (
                    self.at(i + 3) == "." and self.at(i + 4) in {"set", "free"}
                    and self.seq(i + 5, ".", "clear", "(")
                ):
                    cleared = True
                    continue
                if self.at(i + 3) == ".":
                    part, method = self.at(i + 4), self.at(i + 6)
                    if part in {"set", "free"}:
                        if self.seq(i - 2, "&", "mut") and call in {"take", "replace"}:
                            parens = self.call_parens(i)
                            if parens is not None:
                                used, was_dropped = self.take_result_consumed(parens[1], parens[2])
                                if used:
                                    parts.add(part)
                                    if parts == {"set", "free"}:
                                        handled = True
                                elif was_dropped is not None and not handled:
                                    dropped = was_dropped
                        elif (self.seq(i - 2, "&", "mut") and call in {"swap", "append"}) or (
                            self.at(i + 5) == "." and method in {"drain", "into_iter"}
                        ):
                            parts.add(part)
                            if parts == {"set", "free"}:
                                handled = True
                    # is_empty/assertion, set/free reads are not a consumer.
                elif self.seq(i - 2, "&", "mut"):
                    if call in {"take", "replace"}:
                        parens = self.call_parens(i)
                        if parens is not None:
                            used, was_dropped = self.take_result_consumed(parens[1], parens[2])
                            if used:
                                handled = True
                            elif was_dropped is not None and not handled:
                                dropped = was_dropped
                    else:
                        handled = True  # real mutable delta consumer (atlas, upload, append)
                elif self.at(i - 1) != "&":
                    # A local move of the whole delta can be followed by an
                    # explicit discard. Preserve real by-value submission.
                    if (self.at(i - 1) == "=" and self.at(i + 3) == ";"
                        and self.declaration(i - 2) and IDENT.fullmatch(self.at(i - 2))):
                        _, was_dropped = self.taken_value_consumed(self.at(i - 2), i, i + 4)
                        if was_dropped is not None:
                            if not handled:
                                dropped = was_dropped
                            continue
                    handled = True  # by-value delta transfer, e.g. renderer submission
                continue
            if self.seq(i + 1, ".", "shapes"):
                shapes = True
                continue
            if self.at(i + 1) == ".":
                # Other fields are not evidence of texture consumption.
                continue
            if self.seq(i - 2, "&", "mut"):
                handled = True  # FrameTextures.finish/with_frame or another explicit handoff
            elif self.at(i - 1) != "&" and not call.endswith("!"):
                # Simple local move is not consumption in its own right: an
                # unused/dummy alias should not hide the abandoned producer.
                if (depth < 16 and self.at(i - 1) == "=" and self.at(i + 1) == ";"
                    and self.declaration(i - 2) and IDENT.fullmatch(self.at(i - 2))):
                    alias = self.at(i - 2)
                    if alias == "_":
                        dropped = i
                    else:
                        used, alias_shapes, alias_clear, alias_drop = self.local_usage(
                            alias, i, i + 2, depth + 1,
                            clone_findings=clone_findings, path=path,
                            reported_forgets=reported_forgets, seen_clones=seen_clones,
                            omit_arm=omit_arm,
                        )
                        handled |= used
                        shapes |= alias_shapes
                        cleared |= alias_clear
                        if alias_drop is not None:
                            dropped = alias_drop
                else:
                    handled = True  # return, explicit assignment or whole-output handoff
        return handled, shapes, cleared, dropped

    def _guard_consumer_at(self, pos: int) -> tuple[int, str] | None:
        """Match finish_frame(..., &mut name), .finish(&mut name), or .with_frame(&mut name, ...)."""
        parens = self.call_parens(pos)
        if parens is None:
            return None
        call, call_op, call_close = parens
        # macro!(...) / macro_rules! name {...}, not the brace of if !flag.
        if any(self.at(a - 1) == "!" or self.seq(a - 3, "macro_rules", "!") for a in self.ancestors(call_op)):
            return None
        var = self.at(pos)
        if call == "finish_frame":
            if self.at(pos - 3) not in {"(", ","} or self.at(pos + 1) not in {",", ")"}:
                return None
            if self.at(call_op - 2) == "::" and not self.seq(call_op - 3, "test_textures", "::"):
                return None
            return call_op, f"finish_frame(..., &mut {var})"
        if call == "finish":
            if self.at(call_op - 2) != "." or pos != call_op + 3:
                return None
            if call_close == pos + 1 or (self.at(pos + 1) == "," and call_close == pos + 2):
                return call_op, f".finish(&mut {var})"
        if call == "with_frame":
            if self.at(call_op - 2) != "." or pos != call_op + 3 or self.at(pos + 1) != ",":
                return None
            return call_op, f".with_frame(&mut {var}, ...)"
        return None

    def _first_guard_consumer(
        self, name: str, start: int, scan_start: int, depth: int = 0
    ) -> tuple[int, str, set[str]] | None:
        """Return (call_op, consumer_label, tracked_names) for the first evident ownership handoff."""
        scope = self.parent[start]
        limit = self.scope_end(start)
        parts: set[str] = set()
        shadow_end = -1
        for j in range(scan_start, limit):
            if j >= shadow_end and j in self.unused_closures:
                shadow_end = self.unused_closures[j]
            if j < shadow_end or self.at(j) != name or self.at(j - 1) in {".", "::"}:
                continue
            if self.declaration(j):
                if self.parent[j] == scope:
                    break
                shadow_end = self.scope_end(j)
                continue
            if self.at(j + 1) == "=" and self.parent[j] == scope:
                break
            if (
                self.seq(j + 1, ".", "textures_delta", ".", "clone", "(", ")")
                or self.seq(j + 1, ".", "clone", "(", ")")
                or (
                    self.at(j - 1) == "&"
                    and (self._qualified_clone_call(j, True) is not None
                         or self._qualified_clone_call(j, False) is not None)
                )
            ):
                continue
            call = self.call_name(j)
            if self.seq(j + 1, ".", "shapes"):
                continue  # let _ = &out.shapes is not a discard of the frame.
            if self.wildcard(j) or call in DISCARD_CALLS:
                return None
            if self.seq(j + 1, ".", "drop_without_applying_deltas", "("):
                return None
            if self.seq(j + 1, ".", "textures_delta"):
                if self.seq(j + 3, ".", "clear", "(") or (
                    self.at(j + 3) == "." and self.at(j + 4) in {"set", "free"}
                    and self.seq(j + 5, ".", "clear", "(")
                ):
                    return None
                if self.at(j + 3) == ".":
                    part, method = self.at(j + 4), self.at(j + 6)
                    if part in {"set", "free"}:
                        if self.seq(j - 2, "&", "mut") and call in {"take", "replace"}:
                            parens = self.call_parens(j)
                            if parens is not None and self.take_result_consumed(parens[1], parens[2])[0]:
                                parts.add(part)
                                if parts == {"set", "free"}:
                                    return parens[1], "complete set/free ownership transfer", {name}
                        elif (self.seq(j - 2, "&", "mut") and call in {"swap", "append"}) or (
                            self.at(j + 5) == "." and method in {"drain", "into_iter"}
                        ):
                            parts.add(part)
                            if parts == {"set", "free"}:
                                op = self.call_parens(j)
                                if op is not None and method not in {"drain", "into_iter"}:
                                    return op[1], "complete set/free ownership transfer", {name}
                                return j + 7, "complete set/free ownership transfer", {name}
                elif self.seq(j - 2, "&", "mut"):
                    parens = self.call_parens(j)
                    if parens is not None and not call.endswith("!"):
                        return parens[1], f"{call}(..., &mut {name}.textures_delta)", {name}
                    return None
                elif self.at(j - 1) != "&":
                    parens = self.call_parens(j)
                    if parens is not None and not call.endswith("!"):
                        return parens[1], f"{call}(..., {name}.textures_delta)", {name}
                    return j, f"whole delta transfer of {name}.textures_delta", {name}
                continue
            if self.at(j + 1) == ".":
                continue
            if self.seq(j - 2, "&", "mut"):
                guard = self._guard_consumer_at(j)
                if guard is not None:
                    return guard[0], guard[1], {name}
                parens = self.call_parens(j)
                if parens is not None and not call.endswith("!"):
                    return parens[1], f"{call}(..., &mut {name})", {name}
                return None
            if self.at(j - 1) != "&" and not call.endswith("!"):
                if (
                    depth < 16
                    and self.parent[j] == scope
                    and self.at(j - 1) == "="
                    and self.at(j + 1) == ";"
                    and self.declaration(j - 2)
                    and IDENT.fullmatch(self.at(j - 2))
                ):
                    alias = self.at(j - 2)
                    if alias == "_":
                        return None
                    res = self._first_guard_consumer(alias, j, j + 2, depth + 1)
                    return (res[0], res[1], {name} | res[2]) if res is not None else None
                parens = self.call_parens(j)
                if parens is not None and not call.endswith("!"):
                    return parens[1], f"{call}(..., {name})", {name}
                return j, f"whole output transfer of {name}", {name}
        return None

    def _is_closure_brace(self, blk: int) -> bool:
        if self.at(blk) != "{":
            return False
        if self.at(blk - 1) in {"|", "||"}:
            return True
        head = self.t[self.statement_start(blk):blk]
        if "->" in head and "fn" not in head:
            arrow = head.index("->")
            if arrow > 0 and head[arrow - 1] in {"|", "||"}:
                return True
        return False

    def _skip_closure(self, k: int, end: int) -> int | None:
        """If `k` begins a Rust closure (`|...|` or `||`), return token index after its body."""
        if self.at(k - 1) not in CLOSURE_PREV:
            return None
        if self.at(k) == "||":
            close_bar = k
        else:
            close_bar = -1
            for p in self.siblings(k + 1, end):
                w = self.at(p)
                if w == "|":
                    close_bar = p
                    break
                if w in {";", "=>", "{"}:
                    return None
            if close_bar < 0:
                return None
        # Reject leading `|` match arm patterns (`| A | B => ...`).
        for p in self.siblings(close_bar + 1, end):
            w = self.at(p)
            if w == "=>":
                return None
            if w in {",", ";"}:
                break
        body = close_bar + 1
        if self.at(body) == "->":
            brace = next((p for p in self.siblings(body + 1, end) if self.at(p) in {"{", ";", ","}), -1)
            return self.pair[brace] + 1 if brace >= 0 and self.at(brace) == "{" else None
        if self.at(body) == "{":
            return self.pair[body] + 1
        for p in self.siblings(body, end):
            if self.at(p) in {",", ";"}:
                return p
        return end

    def missing_guard_arm(self, name: str, start: int, scan_start: int, call_op: int,
                          names: set[str], path: str) -> Finding | None:
        """Recheck without the arm containing the first guard; keep all other transfers.

        Deliberately handle only simple run-time if predicates, not constant
        folding, irrefutable patterns, or proofs based on prior delta inspection.
        Neither a guard on the other arm nor a later fallback is lost.
        """
        # The last half of a split set/free handoff may be outside a branch,
        # while the first half is conditional. Recheck each partial extraction
        # as well as the final owner, using the same omit-arm path analysis.
        boundaries = [call_op]
        for j in range(scan_start, call_op):
            if self.at(j) not in names or not self.seq(j + 1, ".", "textures_delta", "."):
                continue
            if self.at(j + 4) not in {"set", "free"}:
                continue
            if (self.seq(j - 2, "&", "mut") and self.call_name(j) in {"take", "replace", "swap", "append"}
                    or self.at(j + 5) == "." and self.at(j + 6) in {"drain", "into_iter"}):
                boundaries.append(j)
        arms = dict.fromkeys(arm for boundary in boundaries for arm in self.ancestors(boundary))
        for arm in arms:
            if arm < scan_start:
                continue  # The frame itself was produced inside this block.
            if self.at(arm) != "{":
                continue
            other = self.at(arm - 1) == "else" and self.at(arm - 2) == "}"
            then = self.pair[arm - 2] if other else arm
            head = self.statement_start(then)
            head += int(self.at(head) == "else")
            if self.at(head) != "if":
                continue
            lo = head + 1 + int(self.at(head + 1) == "!")
            # A flag, field, or predicate call; do not guess the feasibility
            # of constant/compound comparisons or tests on the output itself.
            cond = [self.at(k) for k in self.siblings(lo, then)]
            if cond[-1:] == ["("]:
                cond.pop()
            if (not cond or len(cond) % 2 == 0 or cond[-1].isupper()
                    or any(not IDENT.fullmatch(w) if i % 2 == 0 else w not in {".", "::"}
                           for i, w in enumerate(cond))
                    or any(w in names or w in {"true", "false", "!"} for w in self.t[lo:then])):
                continue
            # Explicitly non-returning alternative does not drop this local.
            opposite = then if other else self.pair[then] + 2
            if (other or self.seq(opposite - 1, "else", "{")) and any(
                w in {"loop", "abort", "exit", "unreachable_unchecked"}
                for w in self.t[opposite + 1:self.pair[opposite]]
            ):
                continue
            if any(self.at(i) in names and self.seq(i + 1, ".", "textures_delta")
                   for i in range(scan_start, head)):
                continue  # The predicate may encode a previously checked empty delta.
            handled, _, cleared, _ = self.local_usage(name, start, scan_start, omit_arm=arm)
            if not (handled or cleared):
                f = self.evidence(head, then, "unguarded-frame-path", path, head)
                missing = "true" if other else "false"
                guard = self.evidence(call_op - 1, self.pair.get(call_op, call_op) + 1, f.code, path)
                sig = hashlib.sha256(f"{f.signature}:{guard.signature}:{missing}".encode("ascii")).hexdigest()
                return Finding(f.path, f.line, f.code, sig,
                               f"`{name}` has no evident consumer on the {missing} path")
        return None

    def pre_finish_panics(
        self, name: str, start: int, scan_start: int, path: str, reported: set[int]
    ) -> list[Finding]:
        """Flag direct assertions, explicit panics, unwrap/expect, or early exits before guard."""
        guard = self._first_guard_consumer(name, start, scan_start)
        if guard is None:
            return []
        call_op, guard_label, names = guard
        scope = self.parent[start]
        anc = call_op
        while self.parent[anc] > scope:
            par = self.parent[anc]
            if self.at(par) == "{" and not self._is_closure_brace(par):
                break
            anc = par
        guard_limit = self.statement_start(anc)
        missing = self.missing_guard_arm(name, start, scan_start, call_op, names, path)
        results: list[Finding] = [missing] if missing else []
        if guard_limit <= scan_start:
            return results

        def touches_raw_delta(lo: int, hi: int) -> str | None:
            for m in range(lo, hi - 2):
                if (
                    self.at(m) in names
                    and self.at(m - 1) not in {".", "::"}
                    and self.seq(m + 1, ".", "textures_delta")
                ):
                    return self.at(m)
            return None

        def emit(line_tok: int, sig_start: int, sig_end: int, trigger: str) -> None:
            raw_var = touches_raw_delta(sig_start, sig_end)
            if raw_var is not None:
                detail = (
                    f"{trigger} inspects {raw_var}.textures_delta before {guard_label}; "
                    f"move raw texture assertion into with_frame"
                )
            else:
                detail = f"{trigger} before {guard_label} while `{name}` is unconsumed"
            f = self.evidence(sig_start, sig_end, "panic-before-finish", path, line_tok)
            results.append(Finding(f.path, f.line, f.code, f.signature, detail))

        def direct_index(k: int) -> tuple[str, int] | None:
            # Narrow to the producing local, straight-line assignment RHS and
            # known potentially panicking Index implementations on FullOutput.
            # A get/first, guarded branch, safe slice or unrelated map is not
            # evidence. Leave arbitrary index expressions to a Rust type checker.
            field = self.at(k + 2)
            if (self.parent[k] != scope or self.at(k + 1) != "." or self.at(k + 3) != "["
                    or field not in {"shapes", "viewport_output"}):
                return None
            close = self.pair[k + 3]
            key = self.t[k + 4:close]
            if field == "shapes":
                if len(key) != 1 or not (IDENT.fullmatch(key[0]) or re.fullmatch(r"\d\w*", key[0])):
                    return None
            elif key[:1] != ["&"] or not self.simple_path(key[1:]):
                return None  # a concrete borrowed viewport ID, e.g. &egui::ViewportId::ROOT
            lhs = self.t[self.statement_start(k):k]
            if lhs in (["if"], ["if", "!"], ["while"], ["match"]):
                return (field, close) if not self.rebound(name, scan_start, k) else None
            if "=" not in lhs:
                return None
            eq = lhs.index("=")
            target = lhs[:eq]
            if (lhs[eq + 1:] not in ([], ["&"], ["&", "mut"]) or not target
                    or not (target[0] == "let" or (len(target) == 1 and IDENT.fullmatch(target[0])))
                    or self.rebound(name, scan_start, k)):
                return None
            return field, close

        def walk(seg_start: int, seg_end: int, loop_depth: int, in_match: bool, stmt_hit: bool) -> bool:
            k = seg_start
            while k < seg_end:
                w = self.at(k)
                if w == ";" or (in_match and w in {",", "=>"}):
                    stmt_hit = False
                    k += 1
                    continue
                if w == "#":
                    if self.at(k + 1) == "[":
                        k = self.pair[k + 1] + 1
                        continue
                    if self.seq(k + 1, "!", "["):
                        k = self.pair[k + 2] + 1
                        continue
                if w in {"|", "||"}:
                    skip_to = self._skip_closure(k, seg_end)
                    if skip_to is not None:
                        k = skip_to
                        continue
                if w == "async":
                    if self.at(k + 1) == "{":
                        k = self.pair[k + 1] + 1
                        continue
                    if self.seq(k + 1, "move", "{"):
                        k = self.pair[k + 2] + 1
                        continue
                if w in {"fn", "struct", "enum", "union", "trait", "impl", "mod"} and self.at(k - 1) not in {".", "::"}:
                    end_item = next(
                        (p for p in self.siblings(k + 1, seg_end) if self.at(p) in {"{", ";"}),
                        seg_end,
                    )
                    if end_item < seg_end and self.at(end_item) == "{":
                        k = self.pair[end_item] + 1
                    else:
                        k = end_item + 1
                    stmt_hit = False
                    continue
                if w == "const" and self.at(k + 1) == "{":
                    k = self.pair[k + 1] + 1
                    continue
                if (
                    w in {"const", "static", "type", "use"}
                    and self.at(k - 1) not in {".", "::", "*", "'", "&"}
                    and (
                        w in {"type", "use"}
                        or bool(IDENT.fullmatch(self.at(k + 1)))
                        or (self.at(k + 1) == "mut" and bool(IDENT.fullmatch(self.at(k + 2))))
                    )
                ):
                    end_item = next((p for p in self.siblings(k + 1, seg_end) if self.at(p) == ";"), seg_end)
                    k = end_item + 1
                    stmt_hit = False
                    continue
                if IDENT.fullmatch(w) and self.at(k + 1) == "!" and self.at(k + 2) in OPEN:
                    macro_close = self.pair[k + 2]
                    if w in PRE_FINISH_PANIC_MACROS and not stmt_hit and k not in reported:
                        reported.add(k)
                        stmt_hit = True
                        emit(k, k, macro_close + 1, f"{w}!")
                    k = macro_close + 1
                    continue
                if (
                    w in PRE_FINISH_UNWRAP_METHODS
                    and self.at(k - 1) == "."
                    and self.at(k + 1) == "("
                    and (w in {"expect", "expect_err"} or self.pair[k + 1] == k + 2)
                ):
                    call_close = self.pair[k + 1]
                    if not stmt_hit and k not in reported:
                        reported.add(k)
                        stmt_hit = True
                        emit(k, self.statement_start(k), call_close + 1, f".{w}()")
                    k = call_close + 1
                    continue
                if w == name and not stmt_hit and k not in reported:
                    index = direct_index(k)
                    if index is not None:
                        field, close = index
                        reported.add(k)
                        stmt_hit = True
                        emit(k, k, close + 1, f"index into {name}.{field}")
                if w == "return" and self.at(k - 1) not in {".", "::"}:
                    if not stmt_hit and k not in reported:
                        reported.add(k)
                        stmt_hit = True
                        emit(k, self.statement_start(k), k + 1, "early `return`")
                    k += 1
                    continue
                if w in {"break", "continue"} and loop_depth == 0 and self.at(k - 1) not in {".", "::"}:
                    if not stmt_hit and k not in reported:
                        reported.add(k)
                        stmt_hit = True
                        emit(k, self.statement_start(k), k + 1, f"early `{w}`")
                    k += 1
                    continue
                if (
                    w == "?"
                    and self.at(k + 1) != "Sized"
                    and (
                        self.at(k - 1) in {")", "]", "}"}
                        or (bool(IDENT.fullmatch(self.at(k - 1))) and self.at(k - 1) not in NON_TRY_PREV)
                    )
                ):
                    if not stmt_hit and k not in reported:
                        reported.add(k)
                        stmt_hit = True
                        emit(k, self.statement_start(k), k + 1, "early `?`")
                    k += 1
                    continue
                if w == "{":
                    close_b = self.pair[k]
                    head = self.t[self.statement_start(k):k]
                    if len(head) >= 3 and head[0] == "'" and head[2] == ":":
                        head = head[3:]
                    is_loop = head[:1] in (["loop"], ["while"]) or (head[:1] == ["for"] and "in" in head)
                    is_match = head[:1] == ["match"] or (
                        "match" in head
                        and head[head.index("match") - 1] in {"=", "(", "[", "{", ",", "=>", "return"}
                    )
                    walk(k + 1, min(close_b, seg_end), loop_depth + int(is_loop), is_match, False)
                    stmt_hit = False
                    k = close_b + 1
                    continue
                if w in {"(", "["}:
                    close_d = self.pair[k]
                    stmt_hit = walk(k + 1, min(close_d, seg_end), loop_depth, False, stmt_hit)
                    k = close_d + 1
                    continue
                k += 1
            return stmt_hit

        walk(scan_start, guard_limit, 0, False, False)
        return results

    def siblings(self, start: int, end: int):
        """Tokens at one delimiter depth, with calls/blocks/patterns kept whole."""
        while start < end:
            yield start
            start = self.pair[start] + 1 if self.at(start) in OPEN else start + 1

    def pattern_end(self, start: int) -> int:
        return next((k for k in self.siblings(start + 1, self.scope_end(start))
                     if self.at(k) in {"=", "in", ":", ";"}), self.scope_end(start))

    def outer_context(self, name: str, use: int, loop: int) -> bool:
        # Only a visible local Context::default() known to predate this loop.
        # Do not guess aliases, parameters, closure arguments or match bindings.
        # An explicit reassignment even at the end of the body can give the
        # next iteration a fresh context. Do not infer retention in that case.
        if any(self.seq(k, name, "=") and not self.declaration(k) and self.at(k - 1) != "."
               for k in range(loop + 1, self.pair[loop])):
            return False
        scopes = set()
        for op in self.ancestors(use):
            scopes.add(op)
            if self.function[op] != self.function[use]:
                break
            if self.at(op) == "{":
                start = self.statement_start(op)
                if self.at(start - 1) == "=>" or any(w in {"|", "||", "match"} for w in self.t[start:op]):
                    return False
        for k in range(use - 1, min(scopes), -1):
            if self.parent[k] not in scopes:
                continue
            word = self.at(k)
            if word == name and self.at(k + 1) == "=" and not self.declaration(k):
                return False
            if word not in {"let", "for"}:
                continue
            end = self.pattern_end(k)
            lhs = self.t[k + 1:end]
            if name not in lhs:
                continue
            if word != "let" or k >= loop or lhs not in ([name], ["mut", name]):
                return False
            if self.at(end) == ":":
                end = next((p for p in self.siblings(end + 1, self.scope_end(k))
                            if self.at(p) in {"=", ";"}), end)
            if self.at(end) != "=":
                return False
            p = next((p for p in self.siblings(end + 1, self.scope_end(k))
                      if self.at(p) in {"(", ";"}), end)
            path = self.t[end + 1:p]
            native = (path == ["Context", "::", "default"] or
                      path[-5:] == ["egui", "::", "Context", "::", "default"])
            return self.simple_path(path) and native and self.seq(p, "(", ")", ";")
        return False

    def rebound(self, name: str, start: int, end: int) -> bool:
        if any(self.seq(p, "&", "mut", name) for p in range(start, end)):
            return True  # e.g. swap(&mut cache, &mut persistent)
        for i in self.siblings(start, end):
            if self.at(i) == "let" and name in self.t[i + 1:self.pattern_end(i)]:
                return True
            if self.seq(i, name, "=") and self.at(i - 1) != ".":
                return True
        return False

    def consumed_frames(self, start: int, end: int, cache: list[str], block: int | None = None):
        """Exact receiver.finish/with_frame(&mut output,...), with its producer."""
        for i in range(start, end):
            if not self.seq(i, *cache, ".") or self.at(i - 1) in {".", "::"}:
                continue
            scope, method = self.parent[i], i + len(cache) + 1
            if scope < 0 or (block is not None and scope != block):
                continue
            if self.at(method) not in {"finish", "with_frame"} or not self.seq(method + 1, "(", "&", "mut"):
                continue
            output = self.at(method + 4)
            if not IDENT.fullmatch(output) or self.at(method + 5) not in {",", ")"}:
                continue
            # Require the *current* local output, initialized from an exact
            # receiver in the same straight-line block. No name-only matching.
            for j in range(i - 1, scope, -1):
                if self.parent[j] != scope or self.at(j) not in {"let", output}:
                    continue
                if self.seq(j, output, "=") and not self.declaration(j):
                    break
                if self.at(j) != "let":
                    continue
                eq = self.pattern_end(j)
                lhs = self.t[j + 1:eq]
                if output not in lhs:
                    continue
                if self.at(eq) == "=" and lhs in ([output], ["mut", output]):
                    receiver = eq + 1
                    dot = receiver + (3 if self.seq(receiver, "self", ".") else 1)
                    if (self.at(dot) == "." and self.at(dot + 1) in PRODUCERS and self.at(dot + 2) == "("
                            and self.at(self.pair[dot + 2] + 1) == ";"
                            and (self.at(dot + 1) != "end_pass" or self.seq(dot + 2, "(", ")"))):
                        yield i, receiver, self.t[receiver:dot]
                break

    def helper_uses_cache(self, literal: int, field: str, ctx: str) -> bool:
        # Tie the actual type and *both* named fields to a method which is
        # called on this instance. Similar-looking payloads are not renderers.
        typ = self.at(literal - 1)
        binding = self.binding(literal)
        if not binding or not IDENT.fullmatch(typ) or self.at(self.pair[literal] + 1) != ";":
            return False
        after, scope = self.pair[literal] + 2, self.parent[literal]
        if scope < 0:
            return False
        calls = set()
        for p in self.siblings(after, self.pair[scope]):
            if self.at(p) == "let" and binding[0] in self.t[p + 1:self.pattern_end(p)]:
                break
            if self.seq(p, binding[0], "=") or (self.seq(p, binding[0], ".")
                    and self.at(p + 2) in {ctx, field} and self.at(p + 3) == "="):
                break
            if self.seq(p, binding[0], ".") and self.at(p + 3) == "(":
                calls.add(self.at(p + 2))
        if not calls:
            return False
        # A same-named local type hides a module-level type and its methods.
        type_scopes = {self.parent[j] for j, w in enumerate(self.t)
                       if w in {"struct", "enum", "type"} and self.at(j + 1) == typ}
        visible = next((s for s in [*self.ancestors(literal), -1] if s in type_scopes), None)
        for j, w in enumerate(self.t):
            if w != "impl" or self.parent[j] != visible or self.at(j + 1) != typ:
                continue
            body = next((p for p in self.siblings(j + 2, self.scope_end(j))
                         if self.at(p) in {"{", ";", "for"}), j)
            if self.at(body) == "{":
                for consume, _, receiver in self.consumed_frames(body + 1, self.pair[body], ["self", ".", field]):
                    method_body = next((p for p in self.ancestors(consume)
                                        if self.function[p] != self.function[consume]), None)
                    if (method_body is not None and self.parent[method_body] == body
                            and self.function[consume] in calls and receiver == ["self", ".", ctx]):
                        return True
        return False

    def loop_cache_reset(self, i: int) -> bool:
        loop = None
        for op in self.ancestors(i):
            if self.function[op] != self.function[i]:
                break
            if self.at(op) == "{":
                head = self.t[self.statement_start(op):op]
                if head[:1] in (["loop"], ["while"]) or (head[:1] == ["for"] and "in" in head):
                    loop = op
                    break
        if loop is None:
            return False
        start, block = self.statement_start(i), self.parent[i]
        # Local initialized directly with the constructor, not a chain or
        # argument. The frame can be bound before *or* after the fresh cache.
        if self.at(start) == "let" and self.at(i + 5) == ";":
            eq = next((p for p in self.siblings(start + 1, i) if self.at(p) == "="), i)
            lhs = self.t[start + 1:eq]
            if lhs[:1] == ["mut"]:
                lhs = lhs[1:]
            if len(lhs) != 1 or not self.simple_path(self.t[eq + 1:i + 1]):
                return False
            for consume, use, receiver in self.consumed_frames(i + 6, self.pair[block], lhs, block):
                if (len(receiver) == 1 and not self.rebound(lhs[0], i + 6, consume)
                        and self.outer_context(receiver[0], use, loop)):
                    return True
        # Named struct fields must pair this fresh cache with an outer
        # reference; verify their relationship in the inherent implementation.
        if (self.at(block) == "{" and self.at(start + 1) == ":" and self.at(i + 5) in {",", "}"}
                and self.simple_path(self.t[start + 2:i + 1])):
            for key in self.siblings(block + 1, self.pair[block]):
                if (IDENT.fullmatch(self.at(key)) and self.seq(key + 1, ":", "&")
                        and IDENT.fullmatch(self.at(key + 3)) and self.at(key + 4) in {",", "}"}
                        and self.outer_context(self.at(key + 3), key + 3, loop)
                        and self.helper_uses_cache(block, self.at(start), self.at(key))):
                    return True
        return False

    def misplaced_cache_uses(self, path: str):
        """An unused caller cache and a sibling helper consuming its name.

        This is a positive refactoring witness, not a general unresolved-name
        check. Only link unqualified statement calls to an unambiguous free fn
        in the very same module. Unknown receivers alone are never findings.
        """
        def import_contains(pos: int, name: str) -> bool:
            if self.at(pos) != "use":
                return False
            end = next((p for p in self.siblings(pos + 1, self.scope_end(pos))
                        if self.at(p) == ";"), self.scope_end(pos))
            return name in self.t[pos + 1:end]

        reported = set()
        for i, word in enumerate(self.t):
            if word != "FrameTextures" or not self.seq(i + 1, "::", "default", "(", ")", ";"):
                continue
            caller = self.parent[i]
            if self.at(caller) != "{" or not self.function[i] or self.function[caller]:
                continue  # Only a direct local in an ordinary function body.
            module = self.parent[caller]
            if module >= 0 and self.at(module - 2) != "mod":
                continue
            start = self.statement_start(i)
            if self.at(start) != "let":
                continue
            k = start + 1 + int(self.at(start + 1) == "mut")
            cache = self.at(k)
            if (not IDENT.fullmatch(cache) or cache == "_" or self.at(k + 1) != "="
                    or not self.simple_path(self.t[k + 2:i + 1])):
                continue
            end = self.pair[caller]
            if self.t[caller + 1:end].count(cache) != 1:
                continue  # Used, passed to a helper, captured, or shadowed.
            if any(w == "use" and import_contains(j, "*")
                   for j, w in enumerate(self.t[caller + 1:end], caller + 1)):
                continue  # A local import may supply a different callee.
            items = list(self.siblings(module + 1, self.pair.get(module, len(self.t))))
            # Named module imports/statics can supply the bare receiver. For
            # imports, count group and alias names too rather than guessing.
            if any((self.at(j) in {"static", "const"} and self.at(j + 1 + int(self.at(j + 1) == "mut")) == cache)
                   or import_contains(j, cache)
                   for j in items):
                continue
            direct = Counter(self.at(j) for j in self.siblings(i + 6, end)
                             if IDENT.fullmatch(self.at(j)) and self.at(j - 1) in {";", "}"}
                             and self.at(j + 1) == "(" and self.at(self.pair[j + 1] + 1) == ";")
            owner = next((j for j in reversed(items) if j < caller and self.seq(j, "fn", self.function[i])), None)
            if owner is None:
                continue
            for callee, count in direct.items():
                # A parameter, local, import or nested item of the same name
                # could shadow the sibling called here.
                if callee == self.function[i] or self.t[owner + 2:end].count(callee) != count:
                    continue
                defs = [j for j in items if self.seq(j, "fn", callee)]
                if len(defs) != 1 or self.at(defs[0] + 2) != "(":
                    continue
                args = defs[0] + 2
                body = self.pair[args] + 1
                if self.at(body) != "{" or cache in self.t[args + 1:body]:
                    continue
                limit = self.pair[body]
                # Any other spelling of the name may introduce a local/alias,
                # pattern, closure parameter or import. Nested items and local
                # glob imports are ambiguous; leave those to the Rust compiler.
                consumers = {use for use, _, _ in self.consumed_frames(body + 1, limit, [cache])}
                if not consumers or any(w == "fn" or (w == cache and j not in consumers)
                                        or (w == "use" and import_contains(j, "*"))
                                        for j, w in enumerate(self.t[body + 1:limit], body + 1)):
                    continue
                for use in sorted(consumers - reported):
                    yield self.evidence(use, use + 6, "misplaced-frame-cache", path)
                reported.update(consumers)

    def context_reentries(self, path: str):
        """Only exact, witnessed egui Context/Ui receivers and same-file helper calls.

        Resolve proven egui::Context / egui::Ui parameters, local default
        constructors, explicit same-origin borrows (such as ui.ctx()), and
        unambiguous same-file helpers that synchronously read a Context getter
        on a passed parameter. Decline ambiguous occurrences (including shadow
        patterns), deferred closures, async helpers, macro token trees and
        non-egui receivers rather than guessing.
        """
        t = self.t

        @dataclass(frozen=True)
        class FnInfo:
            fn_tok: int
            name: str
            args: int
            body: int
            parent: int
            mod: int
            is_async: bool
            param_by_name: dict[str, tuple[int, str | None, int]]

        @dataclass(frozen=True)
        class ModInfo:
            types_defined: frozenset[str]
            values_defined: frozenset[str]
            egui_shadowed: bool
            has_super_glob: bool
            other_glob: bool
            use_clauses: tuple[tuple[int, tuple[str, ...]], ...]

        mod_cache: dict[int, ModInfo] = {}
        type_cache: dict[tuple[int, int, str, bool], str | None] = {}

        def is_mod_brace(scope: int) -> bool:
            return scope == -1 or (
                self.at(scope) == "{" and self.at(scope - 2) == "mod"
                and bool(IDENT.fullmatch(self.at(scope - 1)))
            )

        def enclosing_module(pos: int) -> int:
            for s in self.ancestors(pos):
                if (self.at(s) == "{" and self.at(s - 2) == "mod"
                        and IDENT.fullmatch(self.at(s - 1))):
                    return s
            return -1

        def module_info(scope: int) -> ModInfo:
            cached = mod_cache.get(scope)
            if cached is not None:
                return cached
            types_defined: set[str] = set()
            values_defined: set[str] = set()
            egui_shadowed = False
            has_super_glob = False
            other_glob = False
            use_clauses: list[tuple[int, tuple[str, ...]]] = []
            for j in self.siblings(scope + 1, self.pair.get(scope, len(t))):
                w = self.at(j)
                if w in {"mod", "type", "struct", "enum", "trait", "union"}:
                    decl = self.at(j + 1)
                    if IDENT.fullmatch(decl):
                        types_defined.add(decl)
                        if decl == "egui":
                            egui_shadowed = True
                elif w in {"const", "static"}:
                    decl = self.at(j + 1 + int(self.at(j + 1) == "mut"))
                    if IDENT.fullmatch(decl):
                        values_defined.add(decl)
                elif w == "use":
                    end = next((k for k in self.siblings(j + 1, self.scope_end(j))
                                if t[k] == ";"), j + 1)
                    clause = tuple(t[j + 1:end])
                    use_clauses.append((j, clause))
                    if "egui" in clause and (
                        clause[-1:] == ("egui",) or ("as" in clause and "egui" in clause[1:])
                    ):
                        egui_shadowed = True
                    if "*" in clause:
                        if clause == ("super", "::", "*"):
                            has_super_glob = True
                        else:
                            other_glob = True
            info = ModInfo(
                frozenset(types_defined),
                frozenset(values_defined),
                egui_shadowed,
                has_super_glob,
                other_glob,
                tuple(use_clauses),
            )
            mod_cache[scope] = info
            return info

        def egui_use_imports(use_pos: int, target: str) -> bool:
            if self.seq(use_pos, "use", "egui", "::", target, ";"):
                return True
            if self.seq(use_pos, "use", "egui", "::", "{"):
                return any(
                    t[k] == target and self.at(k - 1) in {"{", ","} and self.at(k + 1) in {"}", ","}
                    for k in self.siblings(use_pos + 4, self.pair[use_pos + 3])
                )
            return False

        def egui_type_kind(words: list[str], fn_tok: int, at: int) -> str | None:
            if words[:1] == ["::"] and len(words) > 2:
                words = words[1:]
            if words == ["egui", "::", "Context"]:
                target, bare = "Context", False
            elif words == ["Context"]:
                target, bare = "Context", True
            elif words == ["egui", "::", "Ui"]:
                target, bare = "Ui", False
            elif words == ["Ui"]:
                target, bare = "Ui", True
            else:
                return None
            # Cache by (enclosing module of fn, innermost block of `at`, target, bare).
            mod = enclosing_module(fn_tok)
            at_block = next((s for s in self.ancestors(at) if self.at(s) == "{"), -1)
            ckey = (mod, at_block, target, bare)
            if ckey in type_cache:
                return type_cache[ckey]
            result: str | None = None
            visible = {-1, *(s for s in self.ancestors(at) if self.at(s) == "{")}
            conflict = False
            for scope in visible:
                minfo = module_info(scope)
                if minfo.egui_shadowed or (bare and target in minfo.types_defined):
                    conflict = True
                    break
                if bare:
                    for use_pos, clause in minfo.use_clauses:
                        if target not in clause and "*" not in clause:
                            continue
                        if clause == ("super", "::", "*"):
                            continue
                        if not egui_use_imports(use_pos, target):
                            conflict = True
                            break
                    if conflict:
                        break
            if not conflict:
                if not bare:
                    result = "ctx" if target == "Context" else "ui"
                else:
                    cur = mod
                    while True:
                        minfo = module_info(cur)
                        if any(egui_use_imports(use_pos, target) for use_pos, _ in minfo.use_clauses):
                            result = "ctx" if target == "Context" else "ui"
                            break
                        if minfo.has_super_glob and not minfo.other_glob:
                            if cur >= 0:
                                cur = enclosing_module(cur)
                                continue
                            if target == "Ui":
                                result = "super_ui"
                        break
            type_cache[ckey] = result
            return result

        # Single-pass index of all function definitions in this file.
        all_fn_bodies: dict[int, FnInfo | None] = {}
        free_fns_by_scope: dict[tuple[int, str], list[FnInfo]] = {}
        free_fns: list[FnInfo] = []
        for j, word in enumerate(t):
            if word != "fn" or j + 1 >= len(t) or not IDENT.fullmatch(t[j + 1]):
                continue
            args = j + 2
            if self.at(args) == "<":
                gt = args + 1
                pure_lifetimes = True
                while gt < len(t) and t[gt] != ">":
                    if t[gt] == "'" and IDENT.fullmatch(self.at(gt + 1)):
                        gt += 2
                    elif t[gt] in {",", ":"}:
                        gt += 1
                    else:
                        pure_lifetimes = False
                        break
                args = gt + 1 if pure_lifetimes and self.at(gt) == ">" and self.at(gt + 1) == "(" else -1
            if args < 0 or self.at(args) != "(":
                body = next((k for k in self.siblings(j + 2, self.scope_end(j))
                             if t[k] in {"{", ";"}), -1)
                if body >= 0 and self.at(body) == "{":
                    all_fn_bodies[body] = None
                continue
            body = next((k for k in self.siblings(self.pair[args] + 1, self.scope_end(j))
                         if t[k] in {"{", ";"}), -1)
            if body < 0 or self.at(body) != "{":
                continue
            param_by_name: dict[str, tuple[int, str | None, int]] = {}
            has_self = False
            p_start = args + 1
            p_idx = 0
            close_args = self.pair[args]
            param_slices: list[tuple[int, int]] = []
            for p in self.siblings(args + 1, close_args):
                if t[p] == ",":
                    if p_start < p:
                        param_slices.append((p_start, p))
                    p_start = p + 1
            if p_start < close_args:
                param_slices.append((p_start, close_args))
            for p_s, p_e in param_slices:
                if any(t[k] == "self" for k in range(p_s, p_e)):
                    has_self = True
                p = p_s + int(self.at(p_s) == "mut")
                if p + 2 <= p_e and IDENT.fullmatch(self.at(p)) and self.at(p + 1) == ":":
                    pname = self.at(p)
                    ty = p + 2
                    if self.at(ty) == "&":
                        ty += 1
                        if self.at(ty) == "'":
                            ty += 2
                        ty += int(self.at(ty) == "mut")
                    kind = egui_type_kind(t[ty:p_e], j, p)
                    param_by_name[pname] = (p_idx, kind, p)
                p_idx += 1
            finfo = FnInfo(
                fn_tok=j,
                name=t[j + 1],
                args=args,
                body=body,
                parent=self.parent[j],
                mod=enclosing_module(j),
                is_async=(self.at(j - 1) == "async"),
                param_by_name=param_by_name,
            )
            all_fn_bodies[body] = finfo
            if not has_self and (is_mod_brace(finfo.parent) or finfo.parent in all_fn_bodies):
                free_fns_by_scope.setdefault((finfo.parent, finfo.name), []).append(finfo)
                free_fns.append(finfo)

        def enclosing_fn(pos: int) -> FnInfo | None:
            for s in self.ancestors(pos):
                if s in all_fn_bodies:
                    return all_fn_bodies[s]
            return None

        def is_lowercase_call_open(op: int) -> bool:
            if self.at(op) != "(":
                return False
            end = op - 1
            if self.at(end) == ">":
                depth = 1
                end -= 1
                while end >= 0 and depth:
                    depth += int(self.at(end) == ">") - int(self.at(end) == "<")
                    if depth:
                        end -= 1
                if depth or not self.seq(end - 1, "::", "<"):
                    return False
                end -= 2
            callee = self.at(end)
            if not IDENT.fullmatch(callee) or self.at(end - 1) == "fn":
                return False
            return self.at(end - 1) == "." or callee[0].islower() or callee[0] == "_"

        def check_unshadowed(name: str, start: int, target: int, body: int, mode: str = "ctx") -> tuple[bool, bool]:
            enclosing = set(self.ancestors(target))
            mut_borrowed = False
            for k in range(start, target):
                if t[k] != name or self.at(k - 1) in {".", "::"}:
                    continue
                if self.at(k + 1) == "=" and not self.declaration(k):
                    return False, mut_borrowed
                if self.seq(k - 2, "&", "mut"):
                    if mode == "ctx":
                        return False, mut_borrowed
                    if mode == "cache":
                        mut_borrowed = True
                        continue
                    if self.call_name(k) in {"swap", "replace", "take"}:
                        return False, mut_borrowed
                    par = self.parent[k]
                    if par >= 0 and is_lowercase_call_open(par):
                        continue
                if self.at(k + 1) == "." and self.at(k - 1) not in {"let", "mut", "for"}:
                    continue
                if mode == "ctx" and (
                    (self.at(k - 1) == "=" and self.at(k + 1) == ";")
                    or (self.seq(k - 2, "=", "&") and self.at(k + 1) == ";")
                ):
                    continue
                par = self.parent[k]
                if par >= 0 and is_lowercase_call_open(par):
                    prev = k - 1 if self.at(k - 1) == "&" else k
                    if self.at(prev - 1) in {"(", ","} and self.at(k + 1) in {",", ")"}:
                        continue
                closed = False
                for anc in self.ancestors(k):
                    if anc <= body or anc in enclosing:
                        break
                    if is_lowercase_call_open(anc):
                        closed = True
                        break
                    if self.at(anc) == "{":
                        head = t[self.statement_start(anc):anc]
                        if (head and head[0] in {"if", "else", "while", "for", "loop", "match", "unsafe"}) or self.at(anc - 1) == "=>":
                            closed = True
                            break
                if closed:
                    continue
                return False, mut_borrowed
            return True, mut_borrowed

        def var_unshadowed(name: str, start: int, target: int, body: int) -> bool:
            return check_unshadowed(name, start, target, body, "ctx")[0]

        def resolve_var(
            info: FnInfo, name: str, pos: int, allow_clone: bool = False
        ) -> tuple[str, int, int, str] | None:
            scopes = set(self.ancestors(pos))
            binding: tuple[str, int, int, str] | None = None
            if name in info.param_by_name:
                _, kind, p_pos = info.param_by_name[name]
                if kind is not None:
                    binding = (kind, p_pos, info.body + 1, "param")
            enclosing_blocks = sorted(s for s in scopes if s >= info.body and self.at(s) == "{")
            for blk in enclosing_blocks:
                limit = min(pos, self.pair[blk])
                for i in self.siblings(blk + 1, limit):
                    if t[i] != "let":
                        continue
                    pat_end = self.pattern_end(i)
                    if pat_end >= limit:
                        continue
                    lhs = t[i + 1:pat_end]
                    if name not in lhs:
                        continue
                    stmt_end = next((p for p in self.siblings(pat_end, self.pair[blk]) if t[p] == ";"), -1)
                    if stmt_end < 0 or stmt_end >= pos or lhs not in ([name], ["mut", name]):
                        binding = None
                        continue
                    eq = pat_end
                    ann_kind = None
                    if self.at(eq) == ":":
                        ty_start = eq + 1
                        eq = next((p for p in self.siblings(ty_start, stmt_end) if t[p] == "="), -1)
                        if eq > ty_start:
                            ty = ty_start
                            if self.at(ty) == "&":
                                ty += 1
                                if self.at(ty) == "'":
                                    ty += 2
                                ty += int(self.at(ty) == "mut")
                            ann_kind = egui_type_kind(t[ty:eq], info.fn_tok, i)
                    if eq < 0 or self.at(eq) != "=":
                        binding = None
                        continue
                    rhs = t[eq + 1:stmt_end]
                    if rhs[-4:] == ["::", "default", "(", ")"] and egui_type_kind(rhs[:-4], info.fn_tok, i) == "ctx":
                        binding = ("ctx", i, stmt_end + 1, "fresh")
                    elif ann_kind == "ctx" and (
                        rhs == ["Default", "::", "default", "(", ")"]
                        or rhs[-6:] == ["::", "Default", "::", "default", "(", ")"]
                    ):
                        binding = ("ctx", i, stmt_end + 1, "fresh")
                    elif len(rhs) == 5 and rhs[1:] == [".", "ctx", "(", ")"] and IDENT.fullmatch(rhs[0]):
                        src = resolve_var(info, rhs[0], eq + 1, allow_clone=allow_clone)
                        if src is not None and src[0] == "ui":
                            binding = ("ctx", src[1], stmt_end + 1, src[3])
                        else:
                            binding = None
                    elif len(rhs) in (1, 2) and (len(rhs) == 1 or rhs[0] == "&") and IDENT.fullmatch(rhs[-1]):
                        src = resolve_var(info, rhs[-1], eq + 1, allow_clone=allow_clone)
                        if src is not None and src[0] in {"ctx", "ui"}:
                            binding = (src[0], src[1], stmt_end + 1, src[3])
                        else:
                            binding = None
                    elif allow_clone and (
                        (len(rhs) == 5 and rhs[1:] == [".", "clone", "(", ")"] and IDENT.fullmatch(rhs[0]))
                        or (len(rhs) == 9 and rhs[1:] == [".", "ctx", "(", ")", ".", "clone", "(", ")"]
                            and IDENT.fullmatch(rhs[0]))
                    ):
                        src = resolve_var(info, rhs[0], eq + 1, allow_clone=True)
                        want = "ctx" if len(rhs) == 5 else "ui"
                        if src is not None and src[0] == want:
                            binding = ("ctx", src[1], stmt_end + 1, src[3])
                        else:
                            binding = None
                    elif allow_clone and len(rhs) >= 5 and rhs[-1] == ")" and self.at(stmt_end - 1) == ")":
                        clone_res = resolve_ctx_expr(info, eq + 1, stmt_end, allow_clone=True)
                        if clone_res is not None:
                            binding = ("ctx", clone_res[0][1], stmt_end + 1, clone_res[0][3])
                        elif ann_kind in {"ctx", "ui"}:
                            binding = (ann_kind, i, stmt_end + 1, "local")
                        else:
                            binding = None
                    elif ann_kind in {"ctx", "ui"}:
                        binding = (ann_kind, i, stmt_end + 1, "local")
                    else:
                        binding = None
            if binding is None:
                return None
            if not var_unshadowed(name, binding[2], pos, info.body):
                return None
            return binding

        def is_clone_prefix(words: list[str], fn_tok: int, at: int) -> bool:
            if words[:1] == ["::"]:
                words = words[1:]
            return (
                egui_type_kind(words, fn_tok, at) == "ctx"
                or words in (["Clone"], ["std", "::", "clone", "::", "Clone"], ["core", "::", "clone", "::", "Clone"])
            )

        def resolve_ctx_expr(
            info: FnInfo, start: int, end: int, allow_clone: bool = False, depth: int = 0
        ) -> tuple[tuple[str, int, int, str], str] | None:
            if depth > 6 or start >= end:
                return None
            while start < end and t[start] == "&":
                start += 1
            while start < end and t[start] == "(" and self.pair.get(start) == end - 1:
                start += 1
                end -= 1
                while start < end and t[start] == "&":
                    start += 1
            if start >= end:
                return None
            words = t[start:end]
            if allow_clone and len(words) > 4 and words[-4:] == [".", "clone", "(", ")"]:
                inner = resolve_ctx_expr(info, start, end - 4, allow_clone=True, depth=depth + 1)
                return (inner[0], inner[1]) if inner is not None else None
            if allow_clone and t[end - 1] == ")":
                op = self.pair.get(end - 1, -1)
                if op >= start + 3 and t[op - 1] == "clone" and t[op - 2] == "::":
                    if is_clone_prefix(t[start:op - 2], info.fn_tok, start):
                        inner = resolve_ctx_expr(info, op + 1, end - 1, allow_clone=True, depth=depth + 1)
                        return (inner[0], inner[1]) if inner is not None else None
            if len(words) == 1 and IDENT.fullmatch(words[0]):
                res = resolve_var(info, words[0], start, allow_clone=allow_clone)
                if res is not None and res[0] == "ctx":
                    return res, words[0]
            elif len(words) == 5 and words[1:] == [".", "ctx", "(", ")"] and IDENT.fullmatch(words[0]):
                res = resolve_var(info, words[0], start, allow_clone=allow_clone)
                if res is not None and res[0] in {"ui", "super_ui"}:
                    return ("ctx", res[1], res[2], res[3]), f"{words[0]}.ctx()"
            return None

        def provably_distinct(a: tuple[str, int, int, str], b: tuple[str, int, int, str]) -> bool:
            _, o1, _, s1 = a
            _, o2, _, s2 = b
            if o1 == o2:
                return False
            if s1 == "fresh" and s2 == "fresh":
                return True
            if (s1 == "fresh" and s2 == "param") or (s2 == "fresh" and s1 == "param"):
                return True
            if (s1 == "fresh" and s2 == "local" and o2 < o1) or (s2 == "fresh" and s1 == "local" and o1 < o2):
                return True
            return False

        def is_test_textures_fn_def(finfo: FnInfo) -> bool:
            if len(finfo.param_by_name) != 2:
                return False
            params = sorted(finfo.param_by_name.values(), key=lambda item: item[0])
            if params[0][1] != "ctx":
                return False
            p1_pos = params[1][2]
            close_args = self.pair[finfo.args]
            p1_end = next((p for p in self.siblings(p1_pos, close_args) if t[p] == ","), close_args)
            p1_ty = t[p1_pos + 2:p1_end]
            return "&" in p1_ty and "mut" in p1_ty and "FullOutput" in p1_ty

        def finish_frame_call(caller: FnInfo, name_tok: int) -> tuple[int, bool, list[tuple[int, int]]] | None:
            if self.at(name_tok - 1) in {".", "fn"} or self.at(name_tok + 1) != "(":
                return None
            args = call_args(name_tok + 1)
            if len(args) != 2:
                return None
            call_start = name_tok
            while call_start >= 2 and t[call_start - 1] == "::" and IDENT.fullmatch(t[call_start - 2]):
                call_start -= 2
            if call_start >= 1 and self.at(call_start - 1) == "::":
                call_start -= 1
            if call_start < name_tok:
                if self.seq(name_tok - 2, "test_textures", "::"):
                    return call_start, True, args
                return None
            # Bare finish_frame(...): decline shadowed params/locals or foreign imports/defs.
            if "finish_frame" in caller.param_by_name:
                return None
            enclosing_blocks = sorted(s for s in self.ancestors(name_tok) if s >= caller.body and self.at(s) == "{")
            for blk in enclosing_blocks:
                limit = min(name_tok, self.pair[blk])
                for j in self.siblings(blk + 1, limit):
                    if t[j] == "let" and "finish_frame" in t[j + 1:self.pattern_end(j)]:
                        return None
            for blk in reversed(enclosing_blocks):
                defs = free_fns_by_scope.get((blk, "finish_frame"), [])
                if defs:
                    return (name_tok, True, args) if len(defs) == 1 and is_test_textures_fn_def(defs[0]) else None
            cur = caller.mod
            while True:
                defs = free_fns_by_scope.get((cur, "finish_frame"), [])
                if defs:
                    return (name_tok, True, args) if len(defs) == 1 and is_test_textures_fn_def(defs[0]) else None
                minfo = module_info(cur)
                if "finish_frame" in minfo.values_defined:
                    return None
                imported_tt = False
                for _, clause in minfo.use_clauses:
                    if clause == ("super", "::", "*"):
                        continue
                    has_tt = "test_textures" in clause
                    if "finish_frame" in clause:
                        idxs = [k for k, w in enumerate(clause) if w == "finish_frame"]
                        direct_name = any(
                            not (k + 1 < len(clause) and clause[k + 1] == "as")
                            for k in idxs
                        )
                        if not direct_name:
                            continue
                        if has_tt and not any(k >= 1 and clause[k - 1] == "as" for k in idxs):
                            imported_tt = True
                        else:
                            return None
                    elif has_tt and clause[-2:] == ("::", "*"):
                        imported_tt = True
                if imported_tt:
                    return name_tok, True, args
                if cur >= 0 and minfo.has_super_glob and not minfo.other_glob:
                    cur = enclosing_module(cur)
                    continue
                if minfo.other_glob:
                    return None
                break
            return name_tok, False, args

        def typed_arg(args: int, name: str):
            return next((i for i in self.siblings(args + 1, self.pair[args])
                         if self.seq(i, name, ":")), None)

        def immediate(first: int, target: int, args: int, body: int) -> bool:
            # A nested unproved closure, async block, nested fn, or macro may
            # defer evaluation past the lock. The frozen framegen case evaluates
            # Option::filter synchronously in an if-let; only accept its literal
            # callback on a named Option arg.
            chain = list(self.ancestors(target))
            for anc in chain:
                if anc < first:
                    break
                if self.at(anc - 1) == "!" or self.at(anc - 2) == "!":
                    return False
                if anc > body and anc in all_fn_bodies:
                    return False
            # Walk each enclosing scope from `first` down to `target`, checking
            # only the current statement/argument segment that directly wraps `target`.
            first_scope = self.parent[first] if first < len(t) else -1
            scopes = [s for s in reversed(chain) if s >= first_scope]
            for idx, scope in enumerate(scopes):
                child = scopes[idx + 1] if idx + 1 < len(scopes) else target
                seg_start = max(first, scope + 1)
                for p in self.siblings(seg_start, child):
                    if t[p] in {";", ",", "=>"}:
                        seg_start = p + 1
                skip_to = -1
                for j in self.siblings(seg_start, child):
                    if j < skip_to:
                        continue
                    w = t[j]
                    if w in {"fn", "async"}:
                        return False
                    if w == "||":
                        prev = self.at(j - 1)
                        if prev == "move" or prev in {"(", "[", "{", ",", ";", "=", "=>", ":", "return", "break", "yield"}:
                            return False
                    elif w == "|":
                        prev = self.at(j - 1)
                        if not (prev == "move" or prev in {"(", "[", "{", ",", ";", "=", "=>", ":", "return", "break", "yield"}):
                            continue
                        k = j - 4
                        if (self.seq(k + 1, ".", "filter", "(", "|")
                                and IDENT.fullmatch(self.at(j + 1)) and self.at(j + 2) == "|"):
                            opt = self.at(k)
                            arg = typed_arg(args, opt)
                            before = k - 7 if (self.seq(k - 7, "if", "let", "Some", "(")
                                               and self.seq(k - 2, ")", "=")) else -1
                            if (before >= 0 and arg is not None
                                    and self.seq(arg + 2, "Option", "<")
                                    and opt not in t[body + 1:before]):
                                skip_to = j + 3
                                continue
                        return False
            return True

        def call_args(call_op: int) -> list[tuple[int, int]]:
            close = self.pair[call_op]
            out: list[tuple[int, int]] = []
            start = call_op + 1
            for p in self.siblings(call_op + 1, close):
                if t[p] == ",":
                    if start < p:
                        out.append((start, p))
                    start = p + 1
            if start < close:
                out.append((start, close))
            return out

        def arg_source(caller: FnInfo, a_start: int, a_end: int) -> tuple[str, int, str] | None:
            words = t[a_start:a_end]
            if len(words) in (1, 2) and (len(words) == 1 or words[0] == "&") and IDENT.fullmatch(words[-1]):
                res = resolve_var(caller, words[-1], a_end - 1)
                if res is not None and res[0] in {"ctx", "ui"}:
                    return res[0], res[1], words[-1]
            elif len(words) == 5 and words[1:] == [".", "ctx", "(", ")"] and IDENT.fullmatch(words[0]):
                res = resolve_var(caller, words[0], a_start)
                if res is not None and res[0] in {"ui", "super_ui"}:
                    return "ctx", res[1], words[0]
            return None

        def module_has_name_import(mod: int, name: str) -> bool:
            minfo = module_info(mod)
            if name in minfo.values_defined:
                return True
            for _, clause in minfo.use_clauses:
                if clause == ("super", "::", "*"):
                    continue
                if name in clause or "*" in clause:
                    return True
            return False

        def resolve_callee(caller: FnInfo, callee_tok: int) -> tuple[int, FnInfo] | None:
            if self.at(callee_tok - 1) == ".":
                return None
            name = t[callee_tok]
            if self.seq(callee_tok - 2, "self", "::") and self.at(callee_tok - 3) not in {".", "::"}:
                if module_has_name_import(caller.mod, name):
                    return None
                defs = free_fns_by_scope.get((caller.mod, name), [])
                return (callee_tok - 2, defs[0]) if len(defs) == 1 else None
            if self.seq(callee_tok - 2, "super", "::") and self.at(callee_tok - 3) not in {".", "::"}:
                if caller.mod < 0:
                    return None
                parent_mod = enclosing_module(caller.mod)
                if module_has_name_import(parent_mod, name):
                    return None
                defs = free_fns_by_scope.get((parent_mod, name), [])
                return (callee_tok - 2, defs[0]) if len(defs) == 1 else None
            if self.at(callee_tok - 1) == "::":
                return None
            # Bare call: decline if shadowed by caller parameter or local let.
            if name in caller.param_by_name:
                return None
            enclosing_blocks = sorted(s for s in self.ancestors(callee_tok) if s >= caller.body and self.at(s) == "{")
            for blk in enclosing_blocks:
                limit = min(callee_tok, self.pair[blk])
                for i in self.siblings(blk + 1, limit):
                    if t[i] == "let" and name in t[i + 1:self.pattern_end(i)]:
                        return None
            for blk in reversed(enclosing_blocks):
                defs = free_fns_by_scope.get((blk, name), [])
                if len(defs) == 1:
                    return callee_tok, defs[0]
                if len(defs) > 1:
                    return None
            cur = caller.mod
            while True:
                if module_has_name_import(cur, name):
                    return None
                defs = free_fns_by_scope.get((cur, name), [])
                if len(defs) == 1:
                    return callee_tok, defs[0]
                if len(defs) > 1:
                    return None
                minfo = module_info(cur)
                if cur >= 0 and minfo.has_super_glob and not minfo.other_glob:
                    cur = enclosing_module(cur)
                    continue
                return None

        def ctx_receiver(dot_pos: int) -> tuple[str, int, bool] | None:
            """Match `name.` or `name.ctx().` whose trailing dot is at `dot_pos`."""
            if (dot_pos >= 5 and self.seq(dot_pos - 4, ".", "ctx", "(", ")")
                    and IDENT.fullmatch(self.at(dot_pos - 5)) and self.at(dot_pos - 6) not in {".", "::"}):
                return self.at(dot_pos - 5), dot_pos - 5, True
            if (dot_pos >= 1 and IDENT.fullmatch(self.at(dot_pos - 1))
                    and self.at(dot_pos - 2) not in {".", "::"}):
                return self.at(dot_pos - 1), dot_pos - 1, False
            return None

        # Compute same-file helper summaries: fn.body -> {param_idx: (chain, getter_word, getter_label, param_kind)}.
        summary: dict[int, dict[int, tuple[tuple[str, ...], str, str, str]]] = {}
        summary_fn_names: set[str] = set()
        candidate_helpers = [
            f for f in free_fns
            if not f.is_async and any(k in {"ctx", "ui"} for _, k, _ in f.param_by_name.values())
        ]
        # Pass 1: direct synchronous getters inside each candidate helper.
        for finfo in candidate_helpers:
            origin_to_param = {
                p_pos: (p_idx, p_kind)
                for p_idx, p_kind, p_pos in finfo.param_by_name.values()
                if p_kind in {"ctx", "ui"}
            }
            end = self.pair[finfo.body]
            for i in range(finfo.body + 1, end):
                word = t[i]
                if word not in CONTEXT_GETTERS or not self.seq(i - 1, ".", word, "(", ")"):
                    continue
                if enclosing_fn(i) is not finfo:
                    continue
                recv = ctx_receiver(i - 1)
                if recv is None:
                    continue
                recv_var, recv_start, recv_via_ctx = recv
                res = resolve_var(finfo, recv_var, recv_start)
                if res is None:
                    continue
                r_kind, r_origin, _, _ = res
                if (recv_via_ctx and r_kind != "ui") or (not recv_via_ctx and r_kind != "ctx"):
                    continue
                param = origin_to_param.get(r_origin)
                if param is None:
                    continue
                p_idx, p_kind = param
                if p_idx in summary.get(finfo.body, ()):
                    continue
                if not immediate(finfo.body + 1, recv_start, finfo.args, finfo.body):
                    continue
                getter_label = f"{recv_var}.ctx().{word}()" if recv_via_ctx else f"{recv_var}.{word}()"
                summary.setdefault(finfo.body, {})[p_idx] = ((), word, getter_label, p_kind)
                summary_fn_names.add(finfo.name)

        def propagate_summaries(
            table: dict[int, dict[int, tuple[tuple[str, ...], str, str, str]]],
            names: set[str],
        ) -> None:
            for _ in range(4):
                if not names:
                    break
                changed = False
                for finfo in candidate_helpers:
                    origin_to_param = {
                        p_pos: (p_idx, p_kind)
                        for p_idx, p_kind, p_pos in finfo.param_by_name.values()
                        if p_kind in {"ctx", "ui"}
                    }
                    existing = table.get(finfo.body, {})
                    if len(existing) == len(origin_to_param):
                        continue
                    end = self.pair[finfo.body]
                    for i in range(finfo.body + 1, end):
                        if t[i] not in names or self.at(i + 1) != "(" or self.at(i - 1) in {".", "fn"}:
                            continue
                        if enclosing_fn(i) is not finfo:
                            continue
                        cal = resolve_callee(finfo, i)
                        if cal is None:
                            continue
                        call_start, callee = cal
                        if callee.body == finfo.body or callee.body not in table:
                            continue
                        if not immediate(finfo.body + 1, call_start, finfo.args, finfo.body):
                            continue
                        callee_sum = table[callee.body]
                        for a_idx, (a_start, a_end) in enumerate(call_args(i + 1)):
                            if a_idx not in callee_sum:
                                continue
                            chain, leaf_word, leaf_label, expected_kind = callee_sum[a_idx]
                            src = arg_source(finfo, a_start, a_end)
                            if src is None or src[0] != expected_kind:
                                continue
                            param = origin_to_param.get(src[1])
                            if param is None:
                                continue
                            p_idx, p_kind = param
                            if p_idx not in table.get(finfo.body, ()):
                                table.setdefault(finfo.body, {})[p_idx] = (
                                    (callee.name, *chain), leaf_word, leaf_label, p_kind
                                )
                                names.add(finfo.name)
                                changed = True
                if not changed:
                    break

        # Pass 2: bounded transitive same-file helper propagation (depth up to 4).
        propagate_summaries(summary, summary_fn_names)

        # Same-file helper summaries for finish_frame reentry (write lock inside any callback).
        finish_summary: dict[int, dict[int, tuple[tuple[str, ...], str, str, str]]] = {}
        finish_summary_names: set[str] = set()
        if "finish_frame" in t and not (CONTEXT_WRITERS | CONTEXT_READERS).isdisjoint(t):
            for finfo in candidate_helpers:
                origin_to_param = {
                    p_pos: (p_idx, p_kind)
                    for p_idx, p_kind, p_pos in finfo.param_by_name.values()
                    if p_kind in {"ctx", "ui"}
                }
                end = self.pair[finfo.body]
                for i in range(finfo.body + 1, end):
                    if t[i] != "finish_frame" or enclosing_fn(i) is not finfo:
                        continue
                    ff = finish_frame_call(finfo, i)
                    if ff is None:
                        continue
                    call_start, proven, (a0, _) = ff
                    if not proven or not immediate(finfo.body + 1, call_start, finfo.args, finfo.body):
                        continue
                    arg_ctx = resolve_ctx_expr(finfo, a0[0], a0[1], allow_clone=False)
                    if arg_ctx is None:
                        continue
                    arg_res, arg_label = arg_ctx
                    param = origin_to_param.get(arg_res[1])
                    if param is None:
                        continue
                    p_idx, p_kind = param
                    if p_idx not in finish_summary.get(finfo.body, ()):
                        finish_summary.setdefault(finfo.body, {})[p_idx] = (
                            (), "finish_frame", f"finish_frame({arg_label}, ...)", p_kind
                        )
                        finish_summary_names.add(finfo.name)
            propagate_summaries(finish_summary, finish_summary_names)

        def enclosing_callbacks(pos: int, methods: set[str]):
            for op in self.ancestors(pos):
                if self.at(op) != "(" or self.at(op - 1) not in methods or self.at(op - 2) != ".":
                    continue
                if any(self.at(a - 1) == "!" or self.at(a - 2) == "!" for a in self.ancestors(op)):
                    continue
                bar = op + 1 + int(self.at(op + 1) == "move")
                p_tok = bar + 1 + int(self.at(bar + 1) == "mut")
                if self.at(bar) != "|" or not IDENT.fullmatch(self.at(p_tok)):
                    continue
                if self.at(p_tok + 1) == "|":
                    close_bar = p_tok + 1
                elif self.at(p_tok + 1) == ":":
                    close_bar = next(
                        (k for k in self.siblings(p_tok + 2, self.pair[op]) if t[k] in {"|", ","}),
                        -1,
                    )
                    if close_bar < 0 or t[close_bar] != "|":
                        continue
                else:
                    continue
                if close_bar + 1 > pos:
                    continue
                closure_param = self.at(p_tok)
                recv = ctx_receiver(op - 2)
                if recv is None:
                    continue
                lock_var, lock_start, lock_via_ctx = recv
                if closure_param == lock_var:
                    continue
                yield op, close_bar + 1, self.at(op - 1), lock_var, lock_via_ctx, lock_start, closure_param

        def enclosing_writers(pos: int):
            return enclosing_callbacks(pos, CONTEXT_WRITERS)

        def producer_expr(caller: FnInfo, s: int, e: int) -> tuple[tuple[str, int, int, str], str] | None:
            if e - s < 4 or t[e - 1] != ")":
                return None
            op = self.pair.get(e - 1, -1)
            if op < s + 3 or t[op - 1] not in PRODUCERS or t[op - 2] != ".":
                return None
            if t[op - 1] == "end_pass" and e - 1 != op + 1:
                return None
            return resolve_ctx_expr(caller, s, op - 2, allow_clone=True)

        def resolve_frame_var(
            caller: FnInfo, name: str, pos: int, depth: int = 0
        ) -> tuple[tuple[str, int, int, str], str] | None:
            if depth > 6:
                return None
            scopes = set(self.ancestors(pos))
            enclosing_blocks = sorted(s for s in scopes if s >= caller.body and self.at(s) == "{")
            found: tuple[tuple[str, int, int, str], str, int] | None = None
            for blk in enclosing_blocks:
                limit = min(pos, self.pair[blk])
                for j in self.siblings(blk + 1, limit):
                    if t[j] == "let":
                        pat_end = self.pattern_end(j)
                        if pat_end >= limit:
                            continue
                        lhs = t[j + 1:pat_end]
                        if name not in lhs:
                            continue
                        stmt_end = next((p for p in self.siblings(pat_end, self.pair[blk]) if t[p] == ";"), -1)
                        if stmt_end < 0 or stmt_end >= pos or lhs not in ([name], ["mut", name]):
                            found = None
                            continue
                        eq = pat_end
                        if self.at(eq) == ":":
                            eq = next((p for p in self.siblings(eq + 1, stmt_end) if t[p] == "="), -1)
                        if eq < 0 or self.at(eq) != "=":
                            found = None
                            continue
                        prod = producer_expr(caller, eq + 1, stmt_end)
                        if prod is not None:
                            found = (prod[0], prod[1], stmt_end + 1)
                        elif stmt_end == eq + 2 and IDENT.fullmatch(t[eq + 1]):
                            alias_prod = resolve_frame_var(caller, t[eq + 1], eq + 1, depth + 1)
                            found = (alias_prod[0], alias_prod[1], stmt_end + 1) if alias_prod is not None else None
                        else:
                            found = None
                    elif (
                        t[j] == name
                        and self.at(j + 1) == "="
                        and not self.declaration(j)
                        and self.at(j - 1) not in {".", "::"}
                    ):
                        stmt_end = next((p for p in self.siblings(j + 2, self.pair[blk]) if t[p] == ";"), -1)
                        if stmt_end < 0 or stmt_end >= pos:
                            found = None
                            continue
                        prod = producer_expr(caller, j + 2, stmt_end)
                        found = (prod[0], prod[1], stmt_end + 1) if prod is not None else None
            if found is None or not check_unshadowed(name, found[2], pos, caller.body, "frame")[0]:
                return None
            return found[0], found[1]

        def resolve_frame_producer(
            caller: FnInfo, a_start: int, a_end: int
        ) -> tuple[tuple[str, int, int, str], str] | None:
            s, e = a_start, a_end
            if self.seq(s, "&", "mut"):
                s += 2
            elif self.at(s) == "&":
                s += 1
            if s >= e:
                return None
            if e - s == 1 and IDENT.fullmatch(t[s]):
                return resolve_frame_var(caller, t[s], s)
            return producer_expr(caller, s, e)

        def is_frame_textures_type(words: list[str]) -> bool:
            if words[:1] == ["::"]:
                words = words[1:]
            return self.simple_path(words) and words[-1] == "FrameTextures"

        def resolve_frame_cache(caller: FnInfo, name: str, pos: int) -> tuple[str, int, bool] | None:
            scopes = set(self.ancestors(pos))
            cache: tuple[str, int, int] | None = None
            if name in caller.param_by_name:
                _, _, p_pos = caller.param_by_name[name]
                close_args = self.pair[caller.args]
                p_end = next((p for p in self.siblings(p_pos, close_args) if t[p] == ","), close_args)
                ty = p_pos + 2
                if self.at(ty) == "&":
                    ty += 1
                    if self.at(ty) == "'":
                        ty += 2
                    ty += int(self.at(ty) == "mut")
                if is_frame_textures_type(t[ty:p_end]):
                    cache = ("param_cache", p_pos, caller.body + 1)
            enclosing_blocks = sorted(s for s in scopes if s >= caller.body and self.at(s) == "{")
            for blk in enclosing_blocks:
                limit = min(pos, self.pair[blk])
                for j in self.siblings(blk + 1, limit):
                    if t[j] != "let":
                        continue
                    pat_end = self.pattern_end(j)
                    if pat_end >= limit:
                        continue
                    lhs = t[j + 1:pat_end]
                    if name not in lhs:
                        continue
                    stmt_end = next((p for p in self.siblings(pat_end, self.pair[blk]) if t[p] == ";"), -1)
                    if stmt_end < 0 or stmt_end >= pos or lhs not in ([name], ["mut", name]):
                        cache = None
                        continue
                    eq = pat_end
                    ann_ft = False
                    if self.at(eq) == ":":
                        ty_start = eq + 1
                        eq = next((p for p in self.siblings(ty_start, stmt_end) if t[p] == "="), -1)
                        if eq > ty_start:
                            ann_ft = is_frame_textures_type(t[ty_start:eq])
                    if eq < 0 or self.at(eq) != "=":
                        cache = None
                        continue
                    rhs = t[eq + 1:stmt_end]
                    if rhs[-4:] == ["::", "default", "(", ")"] and is_frame_textures_type(rhs[:-4]):
                        cache = ("explicit_cache", j, stmt_end + 1)
                    elif ann_ft and (
                        rhs == ["Default", "::", "default", "(", ")"]
                        or rhs[-6:] == ["::", "Default", "::", "default", "(", ")"]
                    ):
                        cache = ("explicit_cache", j, stmt_end + 1)
                    else:
                        cache = None
            if cache is None:
                return None
            ok, mut_borrowed = check_unshadowed(name, cache[2], pos, caller.body, "cache")
            return (cache[0], cache[1], mut_borrowed) if ok else None

        def can_both_execute(pos1: int, pos2: int, fn_body: int) -> bool:
            if pos1 >= pos2:
                return False
            anc1 = list(reversed([s for s in self.ancestors(pos1) if s >= fn_body and self.at(s) == "{"]))
            anc2 = list(reversed([s for s in self.ancestors(pos2) if s >= fn_body and self.at(s) == "{"]))
            if not anc1 or not anc2 or anc1[0] != fn_body or anc2[0] != fn_body:
                return False
            d = 0
            while d + 1 < len(anc1) and d + 1 < len(anc2) and anc1[d + 1] == anc2[d + 1]:
                d += 1
            lca = anc1[d]
            # Check match arms in LCA.
            lca_head = t[self.statement_start(lca):lca]
            if lca_head[:1] == ["match"] or "match" in lca_head:
                child1 = anc1[d + 1] if d + 1 < len(anc1) else pos1
                child2 = anc2[d + 1] if d + 1 < len(anc2) else pos2
                if any(t[k] == "=>" for k in self.siblings(child1, child2)):
                    return False
            if d + 1 < len(anc1):
                b1 = anc1[d + 1]
                # Early return/break/continue after pos1 inside b1 prevents reaching pos2 outside b1.
                for k in self.siblings(pos1, self.pair[b1]):
                    if t[k] in {"return", "break", "continue"}:
                        return False
                if d + 1 < len(anc2):
                    b2 = anc2[d + 1]
                    if self.at(b1 - 1) == "=>" or self.at(b2 - 1) == "=>":
                        return False
                    # Walk backward along else / else-if chain from b2 to see if it links to b1.
                    cur = b2
                    while cur > b1:
                        st = self.statement_start(cur)
                        if self.at(st) != "else" or self.at(st - 1) != "}":
                            break
                        prev_open = self.pair.get(st - 1, -1)
                        if prev_open == b1:
                            return False
                        if prev_open <= b1:
                            break
                        cur = prev_open
            return True

        def emit_helper_reentries(
            i: int,
            word: str,
            table: dict[int, dict[int, tuple[tuple[str, ...], str, str, str]]],
            methods: set[str],
            code: str,
        ):
            for op, first, method, lock_var, lock_via_ctx, lock_start, closure_param in enclosing_callbacks(i, methods):
                if closure_param == word:
                    continue
                caller = enclosing_fn(op)
                if caller is None or enclosing_fn(i) is not caller:
                    continue
                cal = resolve_callee(caller, i)
                if cal is None:
                    continue
                call_start, callee = cal
                if call_start < first or callee.body not in table:
                    continue
                lock_res = resolve_var(caller, lock_var, lock_start)
                if lock_res is None:
                    continue
                lock_kind, lock_origin, _, _ = lock_res
                if lock_via_ctx and lock_kind not in {"ui", "super_ui"}:
                    continue
                if not lock_via_ctx and lock_kind not in {"ctx", "ui"}:
                    continue
                if not immediate(first, call_start, caller.args, caller.body):
                    continue
                callee_sum = table[callee.body]
                emitted = False
                for a_idx, (a_start, a_end) in enumerate(call_args(i + 1)):
                    if a_idx not in callee_sum:
                        continue
                    chain, leaf_word, leaf_label, expected_kind = callee_sum[a_idx]
                    src = arg_source(caller, a_start, a_end)
                    if src is None:
                        continue
                    supplied_kind, arg_origin, arg_var = src
                    if closure_param == arg_var or arg_origin != lock_origin or supplied_kind != expected_kind:
                        continue
                    if lock_kind == "super_ui" and not (
                        expected_kind == "ctx" and t[a_start:a_end] == [arg_var, ".", "ctx", "(", ")"]
                    ):
                        continue
                    sig_tokens = [caller.name, method, *t[call_start:i + 1], *t[a_start:a_end], *chain, leaf_word]
                    signature = method + ":" + hashlib.sha256("\0".join(sig_tokens).encode("utf-8")).hexdigest()
                    lock_label = f"{lock_var}.ctx().{method}" if lock_via_ctx else f"{lock_var}.{method}"
                    chain_label = " -> ".join(f"{fn_name}(...)" for fn_name in (callee.name, *chain))
                    yield Finding(
                        path,
                        self.tokens[i].line,
                        code,
                        signature,
                        f"{lock_label}(...) -> {chain_label} -> {leaf_label}",
                    )
                    emitted = True
                if emitted:
                    break

        ctx_events: dict[tuple[int, int], list[tuple[int, tuple, str, str, bool, int, int]]] = {}
        cache_events: dict[tuple[int, int], list[tuple[int, tuple[str, int, int, str], str, str, int, int]]] = {}
        all_lock_methods = CONTEXT_WRITERS | CONTEXT_READERS
        has_lock_methods = not all_lock_methods.isdisjoint(t)

        for i, word in enumerate(t):
            # Case 1: direct Context getter inside a write-lock callback.
            if word in CONTEXT_GETTERS and self.seq(i - 1, ".", word, "(", ")"):
                recv = ctx_receiver(i - 1)
                if recv is None:
                    continue
                recv_var, recv_start, recv_via_ctx = recv
                for op, first, writer, lock_var, lock_via_ctx, lock_start, closure_param in enclosing_writers(recv_start):
                    if closure_param == recv_var:
                        continue
                    caller = enclosing_fn(op)
                    if caller is None or enclosing_fn(i) is not caller:
                        continue
                    lock_res = resolve_var(caller, lock_var, lock_start)
                    recv_res = resolve_var(caller, recv_var, recv_start)
                    if lock_res is None or recv_res is None or lock_res[1] != recv_res[1]:
                        continue
                    if lock_via_ctx and lock_res[0] != "ui":
                        continue
                    if not lock_via_ctx and lock_res[0] not in {"ctx", "ui"}:
                        continue
                    if recv_via_ctx and recv_res[0] != "ui":
                        continue
                    if not recv_via_ctx and recv_res[0] != "ctx":
                        continue
                    if not immediate(first, recv_start, caller.args, caller.body):
                        continue
                    f = self.evidence(recv_start, i + 3, "context-write-reentry", path, i)
                    lock_label = f"{lock_var}.ctx().{writer}" if lock_via_ctx else f"{lock_var}.{writer}"
                    read_label = f"{recv_var}.ctx().{word}()" if recv_via_ctx else f"{recv_var}.{word}()"
                    yield Finding(path, f.line, f.code, writer + ":" + f.signature,
                                  f"{lock_label}(...) -> {read_label}")
                    break
            # Case 2: same-file helper call passing the locked Context/Ui into a synchronous getter or finish_frame.
            elif (word in summary_fn_names or word in finish_summary_names) and self.at(i + 1) == "(" and self.at(i - 1) not in {".", "fn"}:
                if word in summary_fn_names:
                    yield from emit_helper_reentries(i, word, summary, CONTEXT_WRITERS, "context-write-reentry")
                if word in finish_summary_names and has_lock_methods:
                    yield from emit_helper_reentries(i, word, finish_summary, all_lock_methods, "finish-frame-reentry")
            # Case 3: direct test_textures::finish_frame checks (reentry, wrong Context, mixed cache).
            elif word == "finish_frame" and self.at(i + 1) == "(":
                if any(self.at(a - 1) == "!" or self.at(a - 2) == "!" for a in self.ancestors(i)):
                    continue
                caller = enclosing_fn(i)
                if caller is None:
                    continue
                ff = finish_frame_call(caller, i)
                if ff is None:
                    continue
                call_start, proven, (a0, a1) = ff
                prod = resolve_frame_producer(caller, a1[0], a1[1])
                if not proven and prod is None:
                    continue
                # (c) Direct finish_frame(&ctx, &mut f) inside same Context's lock callback.
                if has_lock_methods:
                    reentry_ctx = resolve_ctx_expr(caller, a0[0], a0[1], allow_clone=False)
                    if reentry_ctx is not None:
                        re_res, re_label = reentry_ctx
                        re_var = re_label.split(".", 1)[0]
                        for op, first, method, lock_var, lock_via_ctx, lock_start, closure_param in enclosing_callbacks(call_start, all_lock_methods):
                            if closure_param == re_var or enclosing_fn(op) is not caller:
                                continue
                            lock_res = resolve_var(caller, lock_var, lock_start)
                            if lock_res is None or lock_res[1] != re_res[1]:
                                continue
                            if lock_via_ctx and lock_res[0] not in {"ui", "super_ui"}:
                                continue
                            if not lock_via_ctx and lock_res[0] not in {"ctx", "ui"}:
                                continue
                            if not immediate(first, call_start, caller.args, caller.body):
                                continue
                            f = self.evidence(call_start, self.pair[i + 1] + 1, "finish-frame-reentry", path, i)
                            lock_label = f"{lock_var}.ctx().{method}" if lock_via_ctx else f"{lock_var}.{method}"
                            yield Finding(
                                path,
                                f.line,
                                f.code,
                                method + ":" + f.signature,
                                f"{lock_label}(...) -> finish_frame({re_label}, ...)",
                            )
                            break
                # (a) finish_frame receives an independent wrong Context.
                arg_ctx = resolve_ctx_expr(caller, a0[0], a0[1], allow_clone=True)
                if prod is not None and arg_ctx is not None:
                    prod_res, prod_label = prod
                    arg_res, arg_label = arg_ctx
                    if provably_distinct(prod_res, arg_res):
                        f = self.evidence(call_start, self.pair[i + 1] + 1, "wrong-context-finish", path, i)
                        sig_tokens = [caller.name, "wrong-context-finish", prod_label, *t[call_start:self.pair[i + 1] + 1]]
                        sig = hashlib.sha256("\0".join(sig_tokens).encode("utf-8")).hexdigest()
                        yield Finding(
                            path,
                            f.line,
                            "wrong-context-finish",
                            sig,
                            f"frame from {prod_label} finished on {arg_label}",
                        )
                        continue
                # (b) Record finish_frame consumer for this Context origin.
                if arg_ctx is not None:
                    arg_res, arg_label = arg_ctx
                    ctx_events.setdefault((caller.body, arg_res[1]), []).append(
                        (i, ("finish_frame",), "finish_frame", arg_label, False, call_start, self.pair[i + 1] + 1)
                    )
            # Case 4: explicit FrameTextures::finish / with_frame consumer tracking for (b).
            elif word in {"finish", "with_frame"} and self.at(i - 1) == "." and self.at(i + 1) == "(":
                if i < 2 or not IDENT.fullmatch(t[i - 2]) or self.at(i - 3) in {".", "::"}:
                    continue
                if any(self.at(a - 1) == "!" or self.at(a - 2) == "!" for a in self.ancestors(i)):
                    continue
                args = call_args(i + 1)
                if (word == "finish" and len(args) != 1) or (word == "with_frame" and len(args) < 2):
                    continue
                caller = enclosing_fn(i)
                if caller is None:
                    continue
                cache_name = t[i - 2]
                cache_info = resolve_frame_cache(caller, cache_name, i - 2)
                if cache_info is None:
                    continue
                prod = resolve_frame_producer(caller, args[0][0], args[0][1])
                if prod is None:
                    continue
                prod_res, prod_label = prod
                cache_kind, cache_origin, mut_borrowed = cache_info
                ctx_events.setdefault((caller.body, prod_res[1]), []).append(
                    (i, (cache_kind, cache_origin), cache_name, prod_label, mut_borrowed, i - 2, self.pair[i + 1] + 1)
                )
                if cache_kind == "explicit_cache" and not mut_borrowed:
                    cache_events.setdefault((caller.body, cache_origin), []).append(
                        (i, prod_res, prod_label, cache_name, i - 2, self.pair[i + 1] + 1)
                    )

        # Evaluate (b): same Context consumed by independent caches.
        for (fn_body, _), events in ctx_events.items():
            if len(events) < 2:
                continue
            reported_pairs: set[tuple] = set()
            for idx2 in range(1, len(events)):
                pos2, cid2, clabel2, ctx_label2, mut2, start2, end2 = events[idx2]
                for idx1 in range(idx2):
                    pos1, cid1, clabel1, _, mut1, _, _ = events[idx1]
                    if cid1 == cid2:
                        continue
                    if cid1[0] != "finish_frame" and cid2[0] != "finish_frame" and (mut1 or mut2):
                        continue
                    pair_key = (cid1, cid2) if cid1 < cid2 else (cid2, cid1)
                    if pair_key in reported_pairs:
                        continue
                    if not can_both_execute(pos1, pos2, fn_body):
                        continue
                    reported_pairs.add(pair_key)
                    sig_tokens = [self.function[pos2], "mixed-frame-cache", clabel1, clabel2, *t[start2:end2]]
                    sig = hashlib.sha256("\0".join(sig_tokens).encode("utf-8")).hexdigest()
                    yield Finding(
                        path,
                        self.tokens[pos2].line,
                        "mixed-frame-cache",
                        sig,
                        f"{ctx_label2}: mixed {clabel1} and {clabel2}",
                    )
                    break

        # Evaluate (b2): one explicit FrameTextures cache shared across provably distinct Contexts.
        for (fn_body, _), events in cache_events.items():
            if len(events) < 2:
                continue
            reported_ctx_pairs: set[tuple[int, int]] = set()
            for idx2 in range(1, len(events)):
                pos2, cres2, ctx_label2, cache_label2, start2, end2 = events[idx2]
                for idx1 in range(idx2):
                    pos1, cres1, ctx_label1, _, _, _ = events[idx1]
                    if not provably_distinct(cres1, cres2):
                        continue
                    pair_key = (min(cres1[1], cres2[1]), max(cres1[1], cres2[1]))
                    if pair_key in reported_ctx_pairs:
                        continue
                    if not can_both_execute(pos1, pos2, fn_body):
                        continue
                    reported_ctx_pairs.add(pair_key)
                    sig_tokens = [self.function[pos2], "shared-frame-cache", cache_label2, ctx_label1, ctx_label2, *t[start2:end2]]
                    sig = hashlib.sha256("\0".join(sig_tokens).encode("utf-8")).hexdigest()
                    yield Finding(
                        path,
                        self.tokens[pos2].line,
                        "mixed-frame-cache",
                        sig,
                        f"{cache_label2}: shared across distinct contexts {ctx_label1} and {ctx_label2}",
                    )
                    break

    def in_test_context(self, pos: int, path: str) -> bool:
        """Explicit Rust test attributes or a test target, not function names."""
        if "tests" in path.split("/"):
            return True
        for blk in self.ancestors(pos):
            if self.at(blk) != "{":
                continue
            head = self.t[self.statement_start(blk):blk]
            for j in range(len(head)):
                if head[j:j + 4] == ["#", "[", "test", "]"]:
                    return True
                if head[j:j + 7] == ["#", "[", "cfg", "(", "test", ")", "]"]:
                    return True
        return False

    def manual_test_delta(self, name: str, start: int, end: int, path: str) -> Finding | None:
        """A fixture itself dismantles both command lists rather than a single guard.

        Whole-delta or whole-output transfers are not diagnosed here. Production
        renderers and their genuine decode/validation code stay independent.
        """
        if not self.in_test_context(start, path):
            return None
        fields = {}
        scope = self.parent[start]
        limit = self.scope_end(start)
        shadow_end = -1
        for j in range(end, limit):
            if j in self.unused_closures:
                shadow_end = self.unused_closures[j]
            if j < shadow_end or self.at(j) != name or self.at(j - 1) in {".", "::"}:
                continue
            if self.declaration(j):
                if self.parent[j] == scope:
                    break
                shadow_end = self.scope_end(j)
                continue
            if self.at(j + 1) == "=" and self.parent[j] == scope:
                break
            if not self.seq(j + 1, ".", "textures_delta", "."):
                continue
            field = self.at(j + 4)
            if field not in {"set", "free"}:
                continue
            call = self.call_name(j)
            part_take = self.seq(j - 2, "&", "mut") and call in {"take", "replace"}
            part_drain = self.at(j + 5) == "." and self.at(j + 6) in {"drain", "into_iter"}
            if part_take or part_drain:
                fields.setdefault(field, j)
            if fields.keys() == {"set", "free"}:
                # Both parts handed straight to another owner in one call
                # (rather than a copied local uploader) remain legitimate.
                first, last = sorted(fields.values())
                if part_take and all(
                    self.seq(k - 2, "&", "mut") and self.call_name(k) in {"take", "replace"}
                    for k in fields.values()
                ):
                    calls = [self.call_parens(k) for k in fields.values()]
                    if all(c is not None for c in calls):
                        containers = [self.call_parens(c[1]) for c in calls]
                        if containers[0] is not None and containers[0] == containers[1]:
                            return None
                        aliases = []
                        for c in calls:
                            binding = c[1] - 1
                            stmt = self.t[self.statement_start(binding):binding]
                            aliases.append(stmt[1] if len(stmt) >= 3 and stmt[0] == "let"
                                           and IDENT.fullmatch(stmt[1]) and stmt[2] == "=" else "")
                        if all(aliases):
                            owners = []
                            for a in aliases:
                                occurrences = [k for k in range(last + 5, limit)
                                               if self.at(k) == a and self.at(k - 1) not in {".", "::"}]
                                owners.append(self.call_parens(occurrences[0]) if len(occurrences) == 1 else None)
                            if owners[0] is not None and owners[0] == owners[1]:
                                return None
                return self.evidence(first, last + 5, "manual-test-delta", path, first)
        return None

    def synthetic_test_deltas(self, path: str):
        """Track definite commands in simple, explicitly constructed test locals.

        Unlike run_ui/end_pass, a default delta is empty. Read-only borrowing
        does not retire commands; a direct whole-owner handoff does. Do not
        speculate across aliases, deferred code, or ambiguous type names.
        """
        if FRAME_TYPES.isdisjoint(self.t):
            return

        def egui_path(words):
            return words in (
                ["egui", "::", words[-1]], ["epaint", "::", words[-1]],
                ["egui", "::", "epaint", "::", words[-1]],
            ) if words and words[-1] in FRAME_TYPES else False

        unwind_names = {"catch_unwind", "AssertUnwindSafe"}
        type_names = FRAME_TYPES | {"egui", "epaint", "std"}
        shadows = []
        unwind_imports = []
        for i, word in enumerate(self.t):
            if word in type_names and self.at(i - 1) in {
                "struct", "enum", "union", "type", "trait", "mod",
            }:
                shadows.append((self.parent[i], word))
            if word in unwind_names and (self.at(i - 1) == "fn" or self.declaration(i)):
                shadows.append((self.parent[i], word))
            if word != "use":
                continue

            def imports(start, end, prefix):
                part = prefix[:]
                j = start
                while j < end:
                    tok = self.at(j)
                    if tok in {",", ";"}:
                        part = prefix[:]
                    elif tok == "{":
                        close = self.pair[j]
                        imports(j + 1, close, part)
                        part = prefix[:]
                        j = close
                    elif tok == "as":
                        alias = self.at(j + 1)
                        if alias in type_names | unwind_names:
                            shadows.append((self.parent[i], alias))
                        j += 1
                    elif tok in unwind_names and self.at(j + 1) in {",", ";", "}"}:
                        parts = ["std", "::", "panic", "::"]
                        owner = (self.parent[i], tok)
                        if part in (parts, ["::", *parts]):
                            unwind_imports.append(owner)
                        else:
                            shadows.append(owner)
                    elif tok in type_names and self.at(j + 1) in {",", ";", "}"}:
                        if (tok in FRAME_TYPES and not egui_path(part + [tok])) or (
                            tok not in FRAME_TYPES and part not in ([], ["::"])
                        ):
                            shadows.append((self.parent[i], tok))
                    else:
                        part.append(tok)
                    j += 1

            end = next((j for j in self.siblings(i + 1, self.scope_end(i))
                        if self.at(j) == ";"), None)
            if end is not None:
                imports(i + 1, end + 1, [])

        def frame_type(words, visible):
            if not words or words[-1] not in FRAME_TYPES:
                return None
            if words[:1] == ["::"]:
                return words[-1] if egui_path(words[1:]) else None
            if words[0] not in visible and (len(words) == 1 or egui_path(words)):
                return words[-1]
            return None

        for i, word in enumerate(self.t):
            if word != "let":
                continue
            local = i + 1 + (self.at(i + 1) == "mut")
            name = self.at(local)
            if name == "_" or not IDENT.fullmatch(name):
                continue
            op = local + 1
            annotation = []
            if self.at(op) == ":":
                eq = next((j for j in range(op + 1, min(op + 12, len(self.t)))
                           if self.at(j) in {"=", ";", "{", "}", "("}), -1)
                if eq < 0:
                    continue
                annotation = self.t[op + 1:eq]
                op = eq
            if self.at(op) != "=":
                continue
            close = next((j for j in range(op + 1, min(op + 15, len(self.t)))
                          if self.at(j) in {";", "(", "{", "}"}), -1)
            if close < 0:
                continue
            ancestors = {-1, *self.ancestors(local)}
            visible = {word for owner, word in shadows if owner in ancestors}
            if self.seq(close, "(", ")", ";") and self.seq(close - 2, "::", "default"):
                constructor = self.t[op + 1:close - 2]
                kind = frame_type(constructor, visible)
                if kind is None and constructor in (["Default"], ["std", "::", "default", "::", "Default"]):
                    kind = frame_type(annotation, visible)
                start = close + 3
            elif self.at(close) == "{" and self.at(self.pair[close] + 1) == ";":
                # A manually assembled FullOutput may contain arbitrary
                # fields. Only prove commands added afterwards.
                kind = frame_type(self.t[op + 1:close], visible)
                start = self.pair[close] + 2
            else:
                continue
            if kind is None or not self.in_test_context(local, path):
                continue
            panic_imports = {word for owner, word in unwind_imports if owner in ancestors} - visible
            yield from self.synthetic_delta_events(local, start, name, kind, path, panic_imports, "std" in visible)

    def synthetic_delta_events(self, local, start, name, kind, path, panic_imports, std_shadowed):
        findings = []
        handoffs: dict[int, set[str]] = {}
        reported = set()
        all_fields = {"set", "free"}

        def record(lo, hi, code, detail):
            if (lo, code) in reported:
                return
            reported.add((lo, code))
            ev = self.evidence(lo, hi, code, path)
            findings.append(Finding(ev.path, ev.line, ev.code, ev.signature, f"{name}: {detail}"))

        def receiver(k):
            return self.at(k) == name and self.at(k - 1) not in {".", "::", "'"}

        def owned_path(k):
            if kind == "FullOutput" and self.seq(k + 1, ".", "textures_delta"):
                return k + 3, True
            return k + 1, kind == "TexturesDelta"

        def std_panic_call(op, call):
            if self.at(op) != "(" or self.at(op - 1) != call:
                return None
            p = op - 1
            while self.at(p - 1) == "::" and IDENT.fullmatch(self.at(p - 2)):
                p -= 2
            if p == op - 1:
                return p if call in panic_imports and self.at(p - 1) not in {".", "::"} else None
            if self.t[p:op] == ["std", "::", "panic", "::", call]:
                absolute = self.at(p - 1) == "::"
                return p - int(absolute) if absolute or not std_shadowed else None
            return None

        def synchronous_unwind(k, target):
            # The standard library synchronously invokes this exact inline
            # closure, unlike an arbitrary callback or a stored closure.
            if not self.seq(k, "||", "{"):
                return False
            parent = self.parent[k]
            first = k - (self.at(k - 1) == "move")
            if first != parent + 1 or self.at(parent) != "(":
                return False
            if self.t[target:self.pair[parent]] not in ([], [","]):
                return False
            wrapper = std_panic_call(parent, "AssertUnwindSafe")
            if wrapper is None:
                return std_panic_call(parent, "catch_unwind") is not None
            outer = self.parent[parent]
            return (wrapper == outer + 1 and std_panic_call(outer, "catch_unwind") is not None
                    and self.t[self.pair[parent] + 1:self.pair[outer]] in ([], [","]))

        def conditional(k, hi, initial, loops):
            body = next((j for j in self.siblings(k + 1, hi) if self.at(j) == "{"), hi)
            if body == hi:
                return None
            pending = walk(k + 1, body, initial, loops)
            end = self.pair[body]
            target = [name] if kind == "TexturesDelta" else [name, ".", "textures_delta"]
            empty_only = bool(pending) and self.t[k + 1:body] == target + [".", "is_empty", "(", ")"]
            left = None if empty_only else walk(body + 1, end, pending, loops)
            if self.seq(end + 1, "else", "{"):
                right_end = self.pair[end + 2]
                right = walk(end + 3, right_end, pending, loops)
                return right if left is None else left & right, right_end + 1
            if self.seq(end + 1, "else", "if"):
                alternate = conditional(end + 2, hi, pending, loops)
                if alternate is not None:
                    right, alternate_end = alternate
                    return right if left is None else left & right, alternate_end
            return pending if left is None else left & pending, end + 1

        def walk(lo, hi, pending, loops=0):
            # Track definite liveness only. Fork simple if/else blocks from the
            # same state; never let a conditional consumer prove both paths.
            pending = pending.copy()
            k = lo
            while k < hi:
                w = self.at(k)
                if w in {"|", "||"}:
                    target = self._skip_closure(k, hi)
                    if target is not None:
                        if synchronous_unwind(k, target):
                            before = len(findings)
                            after = walk(k + 2, target - 1, pending, loops)
                            # If a risk occurs before the handoff, a caught
                            # unwind can leave this owner active after the call.
                            if len(findings) == before:
                                pending &= after
                        k = target
                        continue
                if w in {"fn", "mod", "const", "async", "match"} and self.at(k - 1) not in {".", "::"}:
                    body = next((j for j in self.siblings(k + 1, hi)
                                 if self.at(j) in {"{", ";"}), hi)
                    if body < hi:
                        # Matching arms, nested items and deferred bodies
                        # have their own control flow, not a proven join.
                        if w == "match" and name in self.t[k:self.pair.get(body, body) + 1]:
                            pending.clear()
                        k = self.pair.get(body, body) + 1
                        continue
                if w == "if" and self.at(k - 1) not in {".", "::"}:
                    branch = conditional(k, hi, pending, loops)
                    if branch is not None:
                        pending, k = branch
                        continue
                if w in {"&&", "||"}:
                    end = next((j for j in self.siblings(k + 1, hi)
                                if self.at(j) in {";", ","}), hi)
                    walk(k + 1, end, pending, loops)
                    k = end
                    continue
                if receiver(k) and self.declaration(k):
                    if self.seq(k + 1, "=", name, ";"):
                        # The same object was moved into an inline binding,
                        # e.g. to exercise its destructor during unwinding.
                        k += 4
                        continue
                    # A different shadow ends this binding in this block.
                    return pending
                if receiver(k):
                    after, is_delta = owned_path(k)
                    fields = all_fields
                    method_at = after + 1
                    if (is_delta and self.at(after) == "." and self.at(after + 1) in all_fields
                            and self.at(after + 2) == "."):
                        fields = {self.at(after + 1)}
                        method_at = after + 3
                    method = self.at(method_at)
                    if (is_delta and self.at(method_at - 1) == "." and
                            self.at(method_at + 1) == "(" and
                            method in {"push", "free", "insert", "clear"}):
                        close = self.pair[method_at + 1]
                        pending = walk(method_at + 2, close, pending, loops)
                        if method == "clear" and close == method_at + 2:
                            if pending & fields and kind != "FullOutput":
                                record(k, close + 1, "synthetic-delta-clear", "nonempty texture commands")
                            # Manually constructed FullOutput already receives
                            # the existing bare-clear finding for this syntax.
                            pending -= fields
                        elif fields != all_fields:
                            if method in {"push", "insert"} and close > method_at + 2:
                                pending |= fields
                        elif method in {"push", "free"} and close > method_at + 2:
                            pending.add("set" if method == "push" else "free")
                        k = close + 1
                        continue
                    if self.at(after) == "=":
                        # Stop at uncertain replacement; same-named values
                        # after this point need their own constructor proof.
                        return set()
                    if self.at(after) in {",", ")"}:
                        call = self.call_parens(k)
                        first = k - 2 if self.seq(k - 2, "&", "mut") else k
                        if (call is not None and not call[0].endswith("!")
                                and IDENT.fullmatch(call[0]) and self.at(first - 1) in {"(", ","}
                                and self.parent[first] == call[1]):
                            if call[0] not in DISCARD_CALLS:
                                handoffs[call[2]] = all_fields
                            elif pending and first == k:
                                record(k, after, "synthetic-delta-escape", "explicit discard")
                                pending.clear()
                    if (self.at(after) == ";" and
                            (self.at(k - 1) == "=" or self.seq(k - 3, "=", "&", "mut"))):
                        # Direct moves or escaping mutable aliases are
                        # uncertain; simple read-only aliases do not count.
                        if pending and self.wildcard(k):
                            record(k, after, "synthetic-delta-escape", "wildcard discard")
                        pending.clear()
                if IDENT.fullmatch(w) and self.at(k + 1) == "!" and self.at(k + 2) in OPEN:
                    op = k + 2
                    end = self.pair[op]
                    if w in PRE_FINISH_PANIC_MACROS:
                        # The condition (and both operands of assert_eq/ne)
                        # executes before the assertion; format arguments
                        # are conditional and cannot prove a valid handoff.
                        if "assert" in w:
                            cursor = op + 1
                            for _ in range(2 if w.endswith(("_eq", "_ne")) else 1):
                                stop = next((j for j in self.siblings(cursor, end)
                                             if self.at(j) == ","), end)
                                pending = walk(cursor, stop, pending, loops)
                                cursor = stop + 1
                        if pending:
                            record(k, end + 1, "synthetic-delta-escape", w + "!")
                    elif any(receiver(j) and (
                        self.seq(j - 2, "&", "mut") or
                        (self.at(j - 1) in {"(", ","} and self.at(owned_path(j)[0]) in {",", ")", "}"})
                    ) for j in range(op + 1, end)):
                        # An unknown macro may take or mutate this local;
                        # mere read-only logging does not affect liveness.
                        pending.clear()
                    k = end + 1
                    continue
                if (w == "return" or (w in {"break", "continue"} and loops == 0)) and pending:
                    last = next((j for j in self.siblings(k + 1, hi) if self.at(j) == ";"), hi)
                    # Evaluate a returned expression before deciding whether
                    # it actually leaves this owner holding commands.
                    after_expr = walk(k + 1, last, pending, loops)
                    if after_expr and self.t[k + 1:last] != [name] and not (
                        kind == "FullOutput" and self.t[k + 1:last] == [name, ".", "textures_delta"]
                    ):
                        record(k, min(last + 1, hi), "synthetic-delta-escape", "early " + w)
                    k = last + 1
                    continue
                if w == "?" and pending and self.at(k + 1) != "Sized" and (
                    self.at(k - 1) in {")", "]", "}"} or
                    (IDENT.fullmatch(self.at(k - 1)) and self.at(k - 1) not in NON_TRY_PREV)
                ):
                    record(k, k + 1, "synthetic-delta-escape", "early ?")
                if w == "." and self.at(k + 1) in PRE_FINISH_UNWRAP_METHODS and self.at(k + 2) == "(":
                    close = self.pair[k + 2]
                    pending = walk(k + 3, close, pending, loops)
                    if pending:
                        record(k, close + 1, "synthetic-delta-escape", self.at(k + 1) + "()")
                    k = close + 1
                    continue
                if w in OPEN:
                    end = self.pair[k]
                    head = self.t[self.statement_start(k):k] if w == "{" else []
                    is_loop = bool(head and head[0] in {"for", "while", "loop"})
                    after = walk(k + 1, end, pending, loops + int(is_loop))
                    pending = pending & after if is_loop else after
                    pending -= handoffs.pop(end, set())
                    k = end + 1
                    continue
                k += 1
            return pending

        walk(start, self.scope_end(local), set())
        return findings

    def private_delta_clears(self, path: str):
        """Direct typed borrowed delta adapters that only inspect metadata then clear.

        This is deliberately a high-confidence lexical check: a real data
        iteration, decode, transfer or validation of entries is not a bare
        discard, and must not be blocked just because it ends in clear.
        """
        if "TexturesDelta" not in self.t:
            return
        for i, word in enumerate(self.t):
            if word != "TexturesDelta" or self.at(i + 1) not in {",", ")"}:
                continue
            arg = self.parent[i]
            if self.at(arg) != "(":
                continue
            # Restrict to a direct &mut typed parameter of an actual function.
            fn = arg - 2
            if self.at(fn) != "fn" or not IDENT.fullmatch(self.at(fn + 1)):
                continue
            # Public (including restricted visibility) production interfaces
            # can explicitly retire a renderer/context pair. Their caller's
            # lifetime contract is outside this private-adapter heuristic.
            if "pub" in self.t[self.statement_start(fn):fn] and not self.in_test_context(fn, path):
                continue
            p = i
            while self.at(p - 1) == "::" and IDENT.fullmatch(self.at(p - 2)):
                p -= 2
            if not self.seq(p - 3, ":", "&", "mut") or not IDENT.fullmatch(self.at(p - 4)):
                continue
            name = self.at(p - 4)
            end = self.pair[arg]
            body = next((k for k in self.siblings(end + 1, self.scope_end(arg))
                         if self.at(k) in {"{", ";"}), -1)
            if self.at(body) != "{":
                continue
            limit = self.pair[body]
            substantive = False
            for j in range(body + 1, limit):
                if self.at(j) != name or self.at(j - 1) in {".", "::"}:
                    continue
                if self.declaration(j):
                    break  # do not confuse a shadow with the typed argument
                if self.seq(j + 1, ".", "clear", "(", ")"):
                    # A direct end-of-body clear without any real data use.
                    if not substantive and self.parent[j] == body:
                        yield self.evidence(j, j + 6, "private-delta-clear", path, j)
                    continue
                if self.at(j + 1) == "." and self.at(j + 2) in {"set", "free"}:
                    if self.at(j + 3) == "." and self.at(j + 4) in {"len", "is_empty", "clear", "capacity"}:
                        continue
                    substantive = True
                elif self.at(j + 1) == "." and self.at(j + 2) in {"len", "is_empty"}:
                    continue
                elif self.call_parens(j) is not None and not self.call_name(j).endswith("!"):
                    substantive = True

    def scan(self, path: str) -> list[Finding]:
        findings = list(self.private_delta_clears(path))
        reported_forgets = set()
        reported_pre_finish: set[int] = set()
        clone_findings: list[Finding] = []
        seen_clones: set[int] = set()

        def record_forget(pos: int) -> None:
            call = self.call_parens(pos)
            if call is not None and call[0] == "mem::forget":
                reported_forgets.add(call[1])

        for i, word in enumerate(self.t):
            if (word == "FrameTextures" and self.seq(i + 1, "::", "default", "(", ")")
                    and self.loop_cache_reset(i)):
                findings.append(self.evidence(self.statement_start(i), i + 5, "loop-cache-reset", path, i))
            if (word == "FrameTextures" and self.seq(i + 1, "::", "default", "(", ")", ".")
                and self.at(i + 6) in {"finish", "with_frame"} and self.at(i + 7) == "("):
                # A freshly constructed cache cannot carry managed texture
                # state from prior passes. Named persistent caches and the
                # Context-owned finish_frame helper are not this pattern.
                findings.append(self.evidence(i, self.pair[i + 7] + 1, "temporary-frame-cache", path))
            if word == "textures_delta":
                op = i + 3 if self.seq(i + 1, ".", "clear", "(") else (
                    i + 5 if self.at(i + 1) == "." and self.at(i + 2) in {"set", "free"}
                    and self.seq(i + 3, ".", "clear", "(") else -1)
                if op >= 0 and self.pair.get(op) == op + 1:
                    # Include lexical receiver and surrounding function, never a path allowlist.
                    start = max(0, i - 2)
                    findings.append(self.evidence(start, op + 2, "bare-clear", path, i))
            if word == "drop_without_applying_deltas" and self.seq(i - 1, ".", word, "("):
                if self.pair.get(i + 1) == i + 2:
                    findings.append(self.evidence(max(0, i - 2), i + 3, "explicit-discard", path, i))
            if word not in PRODUCERS or not self.seq(i - 1, ".", word, "("):
                continue
            op, close = i + 1, self.pair[i + 1]
            if word == "end_pass" and close != op + 1:
                continue  # Context::end_pass() takes no argument; loader end_pass(pass_index) is not FullOutput
            self.frame_count += 1
            start = self.statement_start(i - 1)
            lhs = self.binding(i - 1)
            # If this result is directly chained to a field, no future caller
            # can rescue the lost delta. Bare clear is already reported.
            if self.at(close + 1) == ".":
                field = self.at(close + 2)
                if field == "textures_delta" and self.seq(close + 3, ".", "clear", "("):
                    continue
                if field in {"shapes", "platform_output", "pixels_per_point", "viewport_output"}:
                    findings.append(self.evidence(start, close + 3, "direct-field", path, i))
                elif field == "textures_delta" and (self.call_name(i) in DISCARD_CALLS or (lhs and lhs[0] == "_")):
                    findings.append(self.evidence(start, close + 3, "explicit-discard", path, i))
                    record_forget(i)
                continue
            if self.call_name(i) in DISCARD_CALLS:
                findings.append(self.evidence(start, close + 1, "explicit-discard", path, i))
                record_forget(i)
                continue
            if self.at(close + 1) != ";":
                # Tail expressions and explicit transfer to an outer call.
                continue
            if lhs:
                name, beginning = lhs
                if name == "_":
                    findings.append(self.evidence(beginning, close + 1, "explicit-discard", path, i))
                    continue
                handled, shapes, cleared, dropped = self.local_usage(
                    name, i - 1, close + 2,
                    clone_findings=clone_findings, path=path,
                    reported_forgets=reported_forgets, seen_clones=seen_clones,
                )
                manual = self.manual_test_delta(name, i - 1, close + 2, path)
                if manual is not None:
                    findings.append(manual)
                if cleared or handled:
                    if handled and not cleared:
                        findings.extend(
                            self.pre_finish_panics(name, i - 1, close + 2, path, reported_pre_finish)
                        )
                    continue  # explicit bare-clear already emitted, or valid transfer
                code = "explicit-discard" if dropped is not None else ("shapes-only" if shapes else "unconsumed-output")
                findings.append(self.evidence(beginning, close + 1, code, path, i))
                if dropped is not None:
                    record_forget(dropped)
            elif not any(x in {"let", "=", "return", "break", "yield"} for x in self.t[start:i]):
                findings.append(self.evidence(start, close + 1, "discarded-call", path, i))
        # Even without a run_ui/end_pass producer in this function, an exact
        # typed owning forget or direct texture field remains diagnostic.
        # Do not duplicate a producer-associated finding already emitted.
        if "forget" in self.t:
            for op, word in enumerate(self.t):
                if word == "(" and op not in reported_forgets and self.mem_forget(op) and self.obvious_forget(op):
                    start = self.statement_start(op)
                    findings.append(self.evidence(start, self.pair[op] + 1, "explicit-discard", path, op))
        extra = list(self.misplaced_cache_uses(path)) if "FrameTextures" in self.t else []
        extra.extend(clone_findings)
        extra.extend(self.synthetic_test_deltas(path))
        need_ctx_checks = (
            (not CONTEXT_GETTERS.isdisjoint(self.t) and not CONTEXT_WRITERS.isdisjoint(self.t))
            or "finish_frame" in self.t
            or "FrameTextures" in self.t
        )
        if need_ctx_checks:
            extra.extend(self.context_reentries(path))
        findings.extend(extra)
        if extra or reported_pre_finish or "forget" in self.t:
            findings.sort(key=lambda finding: finding.line)
        return findings


def scan_text(path: str, source: str) -> tuple[list[Finding], int]:
    if not HINT.search(source):
        return [], 0
    syntax = Syntax(tokenize(source))
    result = syntax.scan(path)
    return result, syntax.frame_count


def source_path(path: str) -> bool:
    parts = path.split("/")
    return (len(parts) >= 3 and parts[0] in ROOTS and path.endswith(".rs")
            and not EXCLUDED.intersection(parts) and bool(SOURCE_DIRS.intersection(parts[1:-1])))


def source_files(root: Path):
    def walk_error(error: OSError):
        raise error

    def local(path: Path) -> bool:
        # Never traverse links/junctions outside the explicit checkout.
        return (not path.is_symlink() and not getattr(os.path, "isjunction", lambda _: False)(path)
                and path.resolve().is_relative_to(root))

    for top in sorted(ROOTS):
        base = root / top
        if not base.is_dir() or not local(base):
            continue
        for directory, dirs, files in os.walk(base, followlinks=False, onerror=walk_error):
            dirs[:] = sorted(d for d in dirs if d not in EXCLUDED and local(Path(directory) / d))
            for name in sorted(files):
                p = Path(directory) / name
                rel = p.relative_to(root).as_posix()
                if source_path(rel) and local(p):
                    yield rel, p


def git(root: Path, *args: str) -> bytes:
    env = dict(os.environ, GIT_OPTIONAL_LOCKS="0", GIT_TERMINAL_PROMPT="0", GIT_NO_LAZY_FETCH="1")
    p = subprocess.run(["git", "-C", str(root), *args], stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env)
    if p.returncode:
        raise ValueError(f"git {' '.join(args[:3])} failed ({p.returncode}): {p.stderr.decode(errors='replace').strip()}")
    return p.stdout


def changed_paths(root: Path, base: str) -> tuple[dict[str, str], dict[str, str]]:
    if not re.fullmatch(r"[0-9a-fA-F]{40}", base):
        raise ValueError("--base requires the full 40-character commit SHA")
    if git(root, "cat-file", "-t", base).strip() != b"commit":
        raise ValueError("--base is not a commit")
    if Path(os.fsdecode(git(root, "rev-parse", "--show-toplevel").strip())).resolve() != root.resolve():
        raise ValueError("--root is not the Git worktree root")
    baseline = {}
    for item in git(root, "ls-tree", "-r", "-z", base, "--", *sorted(ROOTS)).split(b"\0"):
        if not item:
            continue
        header, path = item.split(b"\t", 1)
        _, kind, oid = header.split()
        if kind == b"blob":
            baseline[os.fsdecode(path)] = oid.decode("ascii")
    statuses = git(root, "diff", "--no-ext-diff", "--no-textconv", "--name-status", "-z", "-M", base, "--", *sorted(ROOTS)).split(b"\0")
    previous = {}
    i = 0
    while i < len(statuses) and statuses[i]:
        status = statuses[i].decode("ascii")
        i += 1
        if status.startswith(("R", "C")):
            old, new = os.fsdecode(statuses[i]), os.fsdecode(statuses[i + 1])
            i += 2
            if status.startswith("R"):
                previous[new] = old
        else:
            i += 1
    # Use diff only to recognize renamed paths; compare actual file bytes
    # against the base blob even when Git's worktree/index flags hide edits.
    return baseline, previous


def blob_matches(data: bytes, oid: str) -> bool:
    def digest(raw: bytes) -> str:
        return hashlib.sha1(f"blob {len(raw)}\0".encode("ascii") + raw).hexdigest()
    return digest(data) == oid or (b"\r\n" in data and digest(data.replace(b"\r\n", b"\n")) == oid)


def run(root: Path, base: str | None = None, changed_only: bool = False) -> int:
    if not root.is_absolute() or not root.is_dir():
        raise ValueError("--root must be an existing absolute source directory")
    if changed_only and not base:
        raise ValueError("--changed-only requires --base")
    root = root.resolve()
    old_files, renamed = changed_paths(root, base) if base else ({}, {})
    all_findings: list[Finding] = []
    new_findings: list[Finding] = []
    file_count = changed_count = frame_count = 0
    for path, actual in source_files(root):
        file_count += 1
        try:
            raw = actual.read_bytes()
        except OSError as err:
            raise ValueError(f"{path}: {err}") from err
        previous = renamed.get(path, path) if base else path
        oid = old_files.get(previous) if base else None
        unchanged = bool(base) and oid is not None and blob_matches(raw, oid)
        if changed_only and unchanged:
            continue
        if changed_only:
            changed_count += 1
        try:
            findings, frames = scan_text(path, raw.decode("utf-8"))
        except (OSError, UnicodeError, ValueError) as err:
            raise ValueError(f"{path}: {err}") from err
        frame_count += frames
        all_findings.extend(findings)
        if not base or not findings or unchanged:
            continue
        if oid is not None:
            try:
                previous_text = git(root, "show", f"{base}:{previous}").decode("utf-8")
                previous_findings, _ = scan_text(previous, previous_text)
            except (OSError, UnicodeError, ValueError) as err:
                raise ValueError(f"{base}:{previous}: {err}") from err
            available = Counter(f.key() for f in previous_findings)
            for finding in findings:
                key = finding.key()
                if available[key] > 0:
                    available[key] -= 1
                else:
                    new_findings.append(finding)
        else:
            new_findings.extend(findings)
        # Exact base blob (including equivalent checkout line endings) has
        # identical lexical content. Untracked/modified files cannot bypass this.
    if not file_count or (not changed_only and not frame_count):
        raise ValueError(f"empty scan: {file_count} Rust files / {frame_count} run_ui/end_pass calls")
    shown = new_findings if base else all_findings
    for finding in sorted(shown, key=lambda f: (f.path, f.line, f.code)):
        detail = f"{finding.detail}: " if finding.detail else ""
        print(f"{finding.path}:{finding.line}: {finding.code}: {detail}{REASONS[finding.code]}")
    if changed_only:
        print(
            f"Changed-only since {base}: {file_count} files compared; "
            f"{changed_count} changed scanned; {frame_count} frame calls; "
            f"{len(new_findings)} new violations"
        )
    else:
        print(f"Scanned {file_count} Rust files; {frame_count} frame calls; {len(all_findings)} total violations"
              + (f"; {len(new_findings)} new since {base}" if base else ""))
    for code, count in sorted(Counter(f.code for f in shown).items()):
        print(f"  {code}: {count}")
    return int(bool(shown))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--base", help="full baseline commit SHA (new violations only)")
    parser.add_argument(
        "--changed-only",
        action="store_true",
        help="requires --base; skip files whose bytes match --base before scanning",
    )
    args = parser.parse_args(argv)
    try:
        return run(args.root, args.base, changed_only=args.changed_only)
    except (OSError, ValueError, UnicodeError, subprocess.SubprocessError) as error:
        print(f"texture lint: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
