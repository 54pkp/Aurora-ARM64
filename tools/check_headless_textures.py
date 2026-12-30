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
CONTEXT_GETTERS = {"viewport_id", "cumulative_frame_nr", "cumulative_pass_nr"}
HINT = re.compile(r"\b(?:run_ui|end_pass|textures_delta|drop_without_applying_deltas|FrameTextures|forget|viewport_id|cumulative_frame_nr|cumulative_pass_nr)\b")
DISCARD_CALLS = {"drop", "mem::forget"}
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

    def local_usage(self, name: str, start: int, end: int, depth: int = 0) -> tuple[bool, bool, bool, int | None]:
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
        for i in range(end, limit):
            if i < shadow_end or self.at(i) != name or self.at(i - 1) in {".", "::"}:
                continue
            if self.declaration(i):
                if self.parent[i] == scope:
                    break
                shadow_end = self.scope_end(i)
                continue
            if self.at(i + 1) == "=" and self.parent[i] == scope:
                break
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
                        used, alias_shapes, alias_clear, alias_drop = self.local_usage(alias, i, i + 2, depth + 1)
                        handled |= used
                        shapes |= alias_shapes
                        cleared |= alias_clear
                        if alias_drop is not None:
                            dropped = alias_drop
                else:
                    handled = True  # return, explicit assignment or whole-output handoff
        return handled, shapes, cleared, dropped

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
        """Only exact, witnessed egui Context receivers, not alias/dataflow analysis.

        Resolve a simple function parameter or local default constructor. Decline
        ambiguous occurrences (including shadow patterns), deferred closures,
        macro token trees and non-egui receivers rather than guessing.
        """
        t = self.t

        def wrapper(start: int, read: int):
            for op in self.ancestors(read):
                if self.at(op) != "(" or self.at(op - 1) not in CONTEXT_WRITERS:
                    continue
                name = t[start]
                if not self.seq(op - 3, name, ".") or self.at(op - 4) in {".", "::"}:
                    continue
                # These egui methods each take one immediately-invoked FnOnce.
                bar = op + 1 + int(self.at(op + 1) == "move")
                if (self.at(bar) != "|" or not IDENT.fullmatch(self.at(bar + 1))
                        or self.at(bar + 1) == name or self.at(bar + 2) != "|"
                        or bar + 3 > start):
                    continue
                yield op, bar + 3

        def function_body(use: int):
            name = self.function[use]
            if not name:
                return None
            scopes = set(self.ancestors(use))
            for j in range(use - 1, -1, -1):
                if not self.seq(j, "fn", name, "("):
                    continue
                args = j + 2
                body = next((k for k in self.siblings(self.pair[args] + 1, use)
                             if t[k] in {"{", ";"}), -1)
                if body in scopes and self.at(body) == "{":
                    return j, args, body
            return None

        def context_path(words: list[str], fn: int, at: int) -> bool:
            if words not in (["egui", "::", "Context"], ["Context"]):
                return False
            # Never decide from the identifier "ctx" alone. For a bare type
            # require its import in the declaring module. Decline conflicting
            # visible imports/types, local modules named egui, and macro trees.
            bare = len(words) == 1
            module = self.parent[fn]
            visible = {-1, *self.ancestors(at)}
            imported = False
            for scope in visible:
                if scope != -1 and self.at(scope) != "{":
                    continue
                for j in self.siblings(scope + 1, self.pair.get(scope, len(t))):
                    if (self.at(j) in {"mod", "type", "struct", "enum", "trait", "union"}
                            and self.at(j + 1) in ({"egui", "Context"} if bare else {"egui"})):
                        return False
                    if self.at(j) != "use":
                        continue
                    end = next((k for k in self.siblings(j + 1, self.scope_end(j))
                                if t[k] == ";"), j + 1)
                    clause = t[j + 1:end]
                    if "egui" in clause and (clause[-1:] == ["egui"] or "as" in clause and "egui" in clause[1:]):
                        return False
                    if not bare or "Context" not in clause and "*" not in clause:
                        continue
                    direct = self.seq(j, "use", "egui", "::", "Context", ";")
                    group = self.seq(j, "use", "egui", "::", "{") and any(
                        t[k] == "Context" and self.at(k - 1) in {"{", ","} and self.at(k + 1) in {"}", ","}
                        for k in self.siblings(j + 4, self.pair[j + 3]))
                    if scope != module or not (direct or group):
                        return False
                    imported = True
            return imported if bare else True

        def typed_arg(args: int, name: str):
            return next((i for i in self.siblings(args + 1, self.pair[args])
                         if self.seq(i, name, ":")), None)

        def proven(fn: int, args: int, body: int, name: str, lock: int, read: int) -> bool:
            # No generic type parameters/where clauses that can hide Context.
            arg = typed_arg(args, name)
            first = body + 1
            known = False
            if arg is not None:
                ty = arg + 2
                if self.at(ty) == "&":
                    ty += 1
                    if self.at(ty) == "'":
                        ty += 2
                    ty += int(self.at(ty) == "mut")
                end = ty
                while end < self.pair[args] and self.at(end) != ",":
                    end += 1
                known = context_path(t[ty:end], fn, arg)
            scopes = set(self.ancestors(lock))
            for i in range(body + 1, lock):
                if t[i] != "let" or self.parent[i] not in scopes:
                    continue
                k = i + 1 + int(self.at(i + 1) == "mut")
                if not self.seq(k, name, "="):
                    continue
                for size in (1, 3):
                    if (self.seq(k + 2 + size, "::", "default", "(", ")", ";")
                            and context_path(t[k + 2:k + 2 + size], fn, k)):
                        known, first = True, k + 7 + size
            if not known:
                return False
            # Every other spelling of the name before the getter must itself
            # be an evident *use*, never a local, closure, or match binding.
            # Accept standalone function calls such as Popup::close_all(ctx).
            for k in range(first, read):
                if t[k] != name or self.at(k + 1) == ".":
                    continue
                par = self.parent[k]
                if self.at(par) == "(" and self.seq(self.pair[par], ")", ";"):
                    prefix = t[self.statement_start(par):par]
                    if self.simple_path(prefix):
                        continue
                return False
            return True

        def immediate(first: int, read: int, args: int, body: int) -> bool:
            # A nested unproved closure may be deferred past the lock. The
            # frozen framegen case evaluates Option::filter synchronously in an
            # if-let; only accept its literal callback on a named Option arg.
            closing = set()
            for j in range(first, read):
                if j in closing or t[j] not in {"|", "||", "fn", "async", "!"}:
                    continue
                if t[j] == "!" and self.at(j + 1) not in OPEN:
                    continue
                k = j - 4
                if (t[j] != "|" or not self.seq(k + 1, ".", "filter", "(", "|")
                        or not IDENT.fullmatch(self.at(j + 1)) or self.at(j + 2) != "|"):
                    return False
                opt = self.at(k)
                arg = typed_arg(args, opt)
                # A pattern binding is not in scope in its own scrutinee.
                before = k
                if (self.seq(k - 7, "if", "let", "Some", "(")
                        and self.seq(k - 2, ")", "=")):
                    before -= 7
                else:
                    return False
                if (arg is None or not self.seq(arg + 2, "Option", "<")
                        or opt in t[body + 1:before]):
                    return False
                closing.add(j + 2)
            return True

        for i, word in enumerate(t):
            if word not in CONTEXT_GETTERS or not self.seq(i - 1, ".", word, "(", ")"):
                continue
            start = i - 2
            name = self.at(start)
            if not IDENT.fullmatch(name) or self.at(start - 1) in {".", "::"}:
                continue
            for op, first in wrapper(start, i):
                if any(self.at(a - 1) == "!" or self.at(a - 2) == "!" for a in self.ancestors(op)):
                    continue
                frame = function_body(op)
                if frame is None:
                    continue
                fn, args, body = frame
                if (proven(fn, args, body, name, op, start)
                        and immediate(first, start, args, body)):
                    # Stable per getter/writer/function; unrelated edits inside
                    # the closure must not make existing debt look new.
                    f = self.evidence(start, i + 3, "context-write-reentry", path, i)
                    writer = self.at(op - 1)
                    yield Finding(path, f.line, f.code, writer + ":" + f.signature,
                                  f"{name}.{writer}(...) -> {name}.{word}()")
                    break

    def scan(self, path: str) -> list[Finding]:
        findings = []
        reported_forgets = set()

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
                handled, shapes, cleared, dropped = self.local_usage(name, i - 1, close + 2)
                if cleared or handled:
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
        if not CONTEXT_GETTERS.isdisjoint(self.t) and not CONTEXT_WRITERS.isdisjoint(self.t):
            extra.extend(self.context_reentries(path))
        findings.extend(extra)
        if extra or "forget" in self.t:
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
