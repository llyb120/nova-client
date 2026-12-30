#!/usr/bin/env python3
"""Optional, author-written user release notes for the existing update manifest.

No commit messages, PR titles, generated prose, or private data are published.
Only the dedicated Chinese PR-body section is accepted. Notes failure is not
an installer failure; preserve the original manifest and report a gap instead.
"""
from __future__ import annotations

import argparse
import base64
import json
from html.parser import HTMLParser
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
import unicodedata
from urllib.parse import quote

KEY = "releaseNotes"
MANIFEST = "update-manifest.json"
MARKER = "nova-release-notes-v1:"
MAX_MANIFEST = 2 * 1024 * 1024
MAX_HISTORY = 64 * 1024
MAX_ENTRIES = 64
MAX_RANGE = 256
DEADLINE = None
MAX_PRS = 32
MAX_LINES = 4
MAX_LINE = 140
CHANNELS = ("develop", "release")
VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+\Z")
SHA = re.compile(r"[0-9a-f]{40}\Z")
CHINESE = re.compile(r"[\u3400-\u9fff]")
HEADING = re.compile(r"^ {0,3}#{1,6}(?:[ \t]+|$)")
NOTES_HEADING = re.compile(r"^ {0,3}## +更新日志(?: +#+)? *$")
FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
INDENT_CODE = re.compile(r"^(?: {4}| {0,3}\t)")
QUOTE = re.compile(r"^ {0,3}>")
LIST = re.compile(r"^( {0,3})([-+*]|[0-9]{1,9}[.)])([ \t]+)")
HTML_START = re.compile(r"<(?:[A-Za-z!?]|/[A-Za-z])")
AUTOLINK = re.compile(r"<(?:[A-Za-z][A-Za-z0-9+.-]{1,31}:[^<>\s]+|[^<>\s@]+@[^<>\s@]+)>")
VOID_TAGS = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr"}



def ver(text):
    if not isinstance(text, str) or not VERSION.fullmatch(text):
        return None
    parts = tuple(int(n) for n in text.split("."))
    return parts if all(n <= 2**53 - 1 for n in parts) else None


def sha_ok(value):
    return isinstance(value, str) and bool(SHA.fullmatch(value))


def tag_for(channel, version):
    return ("dev-v" if channel == "develop" else "v") + version


def pack(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def read_file(path, limit=MAX_MANIFEST):
    with Path(path).open("rb") as f:
        data = f.read(limit + 1)
    if len(data) > limit:
        raise ValueError("metadata exceeds limit")
    return json.loads(data)


def safe_line(text):
    return (isinstance(text, str) and 0 < len(text) <= MAX_LINE
            and text == text.strip() and bool(CHINESE.search(text))
            and not any(unicodedata.category(c) == "Cc" for c in text)
            and not re.search(r"[@<>]|https?://|www\.|\x60{3}|\]\(", text, re.I))


class HtmlBoundary(HTMLParser):
    """Conservative HTML exclusion, including incomplete comments/tags.

    Use the standard HTML tokenizer rather than regex for quoted attributes,
    multiline comments, nested details and raw script/style text. Malformed
    or unclosed HTML may hide subsequent notes, but cannot expose its contents.
    """
    def __init__(self):
        super().__init__(convert_charrefs=False)
        self.stack = []

    @property
    def active(self):
        return bool(self.stack or self.rawdata)

    def handle_starttag(self, tag, attrs):
        if tag not in VOID_TAGS:
            self.stack.append(tag)

    def handle_endtag(self, tag):
        if self.stack and self.stack[-1] == tag:
            self.stack.pop()

    def handle_startendtag(self, tag, attrs):
        pass


def html_candidate_text(line):
    # Do not let a regular Markdown autolink or balanced inline code sample
    # outside the section accidentally swallow a later real heading. The
    # source line remains unchanged for the final safe_line check.
    parts = []
    start = 0
    while True:
        opening = re.search(r"`+", line[start:])
        if opening is None:
            parts.append(line[start:])
            break
        left = start + opening.start()
        right = start + opening.end()
        token = opening.group()
        close = re.search(r"(?<!`)" + token + r"(?!`)", line[right:])
        if close is None:
            parts.append(line[start:])
            break
        parts.append(line[start:left])
        parts.append(" ")
        start = right + close.end()
    return AUTOLINK.sub(" ", "".join(parts))


def strip_comments(line, in_comment):
    # Explicitly track HTML comments. Incremental HTMLParser can keep a
    # completed multiline comment buffered across subsequent feeds on some
    # Python patch versions; never interpret any comment characters as notes.
    parts = []
    had_comment = in_comment
    while line:
        if in_comment:
            at = line.find("-->")
            if at < 0:
                return "".join(parts), True, True
            line = line[at + 3:]
            in_comment = False
        else:
            at = line.find("<!--")
            if at < 0:
                parts.append(line)
                break
            parts.append(line[:at])
            line = line[at + 4:]
            in_comment = had_comment = True
    return "".join(parts), in_comment, had_comment


def visible_top_level_lines(body):
    """Only ordinary visible Markdown lines, not examples/hidden material.

    This is deliberately conservative, not a general Markdown renderer. The
    supported author contract is a top-level H2 and short plain bullets.
    """
    html = HtmlBoundary()
    in_comment = False
    fence = None
    fence_quoted = False
    quote_fence = None
    nested_fence = None
    list_indent = None
    list_lazy = False
    quote_lazy = False
    for line in body.splitlines():
        m = FENCE.match(line)
        quote = QUOTE.match(line)
        quoted_text = line[quote.end():].removeprefix(" ") if quote else ""
        quoted_marker = FENCE.match(quoted_text) if quote else None
        if fence is not None:
            close = quoted_marker if fence_quoted else m
            if close and close[1][0] == fence[0] and len(close[1]) >= len(fence) and not close[2].strip():
                fence = None
                fence_quoted = False
            continue
        if nested_fence is not None:
            close = FENCE.match(line.lstrip(" "))
            if close and close[1][0] == nested_fence[0] and len(close[1]) >= len(nested_fence) and not close[2].strip():
                nested_fence = None
            continue
        if html.active or in_comment:
            # Markdown code examples inside raw HTML cannot end its exclusion.
            if (m or quoted_marker) and not in_comment and not html.rawdata:
                fence = (m or quoted_marker)[1]
                fence_quoted = m is None
            else:
                visible, in_comment, _ = strip_comments(line, in_comment)
                if html.active or HTML_START.search(visible):
                    html.feed(visible + "\n")
            continue
        if not line.strip():
            list_lazy = quote_lazy = False
            yield line
            continue
        if quote:
            quote_lazy = True
            if quote_fence is not None:
                if quoted_marker and quoted_marker[1][0] == quote_fence[0] and len(quoted_marker[1]) >= len(quote_fence) and not quoted_marker[2].strip():
                    quote_fence = None
                continue
            if quoted_marker:
                quote_fence = quoted_marker[1]
                continue
            # Even a comment/HTML opened inside a quote can visually conceal
            # text after the marker disappears. Keep that boundary until its
            # explicit close instead of publishing the ambiguous body.
            visible, in_comment, _ = strip_comments(html_candidate_text(quoted_text), in_comment)
            if HTML_START.search(visible):
                html.feed(visible + "\n")
            continue
        quote_fence = None
        marker = LIST.match(line)
        heading = HEADING.match(line)
        indent = len(line) - len(line.lstrip(" "))
        if list_indent is not None and indent >= list_indent:
            # Nested lists/headings are not the top-level section. Track any
            # nested fence or HTML so unindented-looking contents remain excluded.
            nested = FENCE.match(line[list_indent:])
            if nested:
                nested_fence = nested[1]
            else:
                visible, in_comment, _ = strip_comments(html_candidate_text(line), in_comment)
                if HTML_START.search(visible):
                    html.feed(visible + "\n")
            continue
        if INDENT_CODE.match(line):
            continue
        if m:
            fence = m[1]
            list_indent = None
            list_lazy = quote_lazy = False
            continue
        visible, in_comment, had_comment = strip_comments(html_candidate_text(line), in_comment)
        if marker:
            list_indent = len(marker[1]) + len(marker[2]) + min(len(marker[3]), 4)
            list_lazy = True
        if had_comment or HTML_START.search(visible):
            if HTML_START.search(visible):
                html.feed(visible + "\n")
            continue
        # Unmarked lazy paragraph continuations belong to the preceding
        # quote/list, not a new standalone note. A heading/list starts anew.
        if (quote_lazy or list_lazy) and not (heading or marker):
            continue
        quote_lazy = False
        if not marker:
            list_indent = None
            list_lazy = False
        yield line


def summary(body):
    if not isinstance(body, str):
        return None
    try:
        lines = list(visible_top_level_lines(body))
    except Exception:
        return None  # A malformed author section must never expose raw content.
    starts = [i for i, line in enumerate(lines) if NOTES_HEADING.fullmatch(line)]
    if len(starts) != 1:
        return None
    out = []
    for raw in lines[starts[0] + 1:]:
        if HEADING.match(raw):
            break
        line = re.sub(r"^ {0,3}(?:[-*+][ \t]+|[0-9]+[.)][ \t]+)", "", raw).strip()
        if not line:
            continue
        if not safe_line(line):
            return None
        if line not in out:
            out.append(line)
    return out if 0 < len(out) <= MAX_LINES else None


def count_ok(v):
    return type(v) is int and 0 <= v <= MAX_RANGE


def validate_history(value, channel, version, source_sha=None):
    if (not isinstance(value, dict) or set(value) != {"schemaVersion", "channel", "version", "sourceSha", "entries"}
            or type(value.get("schemaVersion")) is not int or value.get("schemaVersion") != 1):
        return None
    if (channel not in CHANNELS or value.get("channel") != channel
            or value.get("version") != version or not ver(version)
            or not sha_ok(value.get("sourceSha")) or (source_sha and value["sourceSha"] != source_sha)):
        return None
    entries = value.get("entries")
    if not isinstance(entries, list) or not 0 < len(entries) <= MAX_ENTRIES:
        return None
    previous = None
    seen = set()
    for e in entries:
        if (not isinstance(e, dict) or set(e) != {"version", "sourceSha", "fromVersion", "fromSha",
                "rangeComplete", "missingPrs", "unknownCommits", "omittedPrs", "summaries"}
                or not ver(e.get("version")) or not sha_ok(e.get("sourceSha"))):
            return None
        fv, fs = e.get("fromVersion"), e.get("fromSha")
        if (fv is None) != (fs is None):
            return None
        if fv is not None and (not ver(fv) or not sha_ok(fs) or ver(fv) >= ver(e["version"])):
            return None
        if previous is not None and (fv != previous["version"] or fs != previous["sourceSha"]):
            return None
        if type(e.get("rangeComplete")) is not bool or (fv is None and e["rangeComplete"]) or not all(count_ok(e.get(k)) for k in
                ("missingPrs", "unknownCommits", "omittedPrs")):
            return None
        changes = e.get("summaries")
        if not isinstance(changes, list) or len(changes) > MAX_PRS:
            return None
        for item in changes:
            if (not isinstance(item, dict) or set(item) != {"pr", "lines"} or type(item.get("pr")) is not int
                    or not 0 < item["pr"] <= 2**53 - 1 or item["pr"] in seen
                    or not isinstance(item.get("lines"), list) or not 0 < len(item["lines"]) <= MAX_LINES
                    or not all(safe_line(line) for line in item["lines"])):
                return None
            seen.add(item["pr"])
        previous = e
    if (previous["version"] != version or previous["sourceSha"] != value["sourceSha"]
            or len(pack(value)) > MAX_HISTORY):
        return None
    return value


def fallback_entry(version, sha, base=None):
    return {
        "version": version, "sourceSha": sha,
        "fromVersion": base[0] if base else None, "fromSha": base[1] if base else None,
        "rangeComplete": False, "missingPrs": 0, "unknownCommits": 0,
        "omittedPrs": 0, "summaries": [],
    }


def history_with(channel, entry, previous=None):
    entries = list(previous["entries"]) if previous else []
    entries.append(entry)
    out = {"schemaVersion": 1, "channel": channel, "version": entry["version"],
           "sourceSha": entry["sourceSha"], "entries": entries[-MAX_ENTRIES:]}
    while len(pack(out)) > MAX_HISTORY and len(out["entries"]) > 1:
        out["entries"].pop(0)
    if validate_history(out, channel, entry["version"], entry["sourceSha"]) is None:
        raise ValueError("invalid or overlong release-note history")
    return out


def render_body(notes):
    if notes is None:
        return "## 更新日志\n\n本版本暂无可核实的中文更新说明。\n"
    entry = notes["entries"][-1]
    lines = ["## 更新日志", "", f"**v{entry['version']}**" +
             (f"（相对 v{entry['fromVersion']}）" if entry["fromVersion"] else "")]
    for item in entry["summaries"]:
        lines.extend("- " + line for line in item["lines"])
    if not entry["summaries"]:
        if entry["rangeComplete"] and entry["fromSha"] == entry["sourceSha"]:
            lines += ["- 与上一发布的源码相同，无新增变更。"]
        else:
            lines += ["- 暂无已登记的中文更新说明。"]
    if entry["missingPrs"]:
        lines += [f"- 另有 {entry['missingPrs']} 项已合并的 PR 未登记有效中文摘要。"]
    if entry["unknownCommits"]:
        lines += [f"- 另有 {entry['unknownCommits']} 项直接变更或未能确认关联的记录。"]
    if entry["omittedPrs"]:
        lines += [f"- 另有 {entry['omittedPrs']} 项摘要未列出。"]
    if not entry["rangeComplete"]:
        lines += ["- 部分历史或关联记录无法核实，以上仅为已登记内容。"]
    lines += ["", "<!-- " + MARKER + base64.b64encode(pack(notes)).decode("ascii") + " -->", ""]
    return "\n".join(lines)


def manifest_notes(manifest, channel, version, sha=None):
    if not isinstance(manifest, dict) or manifest.get("version") != version or manifest.get("channel") != channel:
        return None
    return validate_history(manifest.get(KEY), channel, version, sha)


def body_for_manifest(path, channel, version, sha):
    return render_body(manifest_notes(read_file(path), channel, version, sha))


def attach_notes(path, channel, version, notes):
    manifest = read_file(path)
    if (not isinstance(manifest, dict) or manifest.get("schemaVersion") != 1
            or manifest.get("version") != version or manifest.get("channel") != channel):
        raise ValueError("update manifest identity mismatch")
    if validate_history(notes, channel, version) is None:
        return False
    manifest[KEY] = notes
    data = json.dumps(manifest, ensure_ascii=False, indent=2).encode("utf-8") + b"\n"
    if len(data) > MAX_MANIFEST:
        return False  # Never make the ordinary updater reject an oversized manifest.
    temp = path.with_name(path.name + ".notes.tmp")
    try:
        temp.write_bytes(data)
        os.replace(temp, path)
    finally:
        if temp.exists():
            temp.unlink()
    return True


def command(args):
    # Keep untrusted PR body/API data out of shell and logs.
    remaining = 20 if DEADLINE is None else DEADLINE - time.monotonic()
    if remaining <= 0:
        raise TimeoutError("release-note collection deadline")
    return subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          text=True, encoding="utf-8", check=True, timeout=min(20, remaining)).stdout


class Github:
    def __init__(self, repo):
        if not isinstance(repo, str) or not re.fullmatch(r"[\w.-]+/[\w.-]+", repo):
            raise ValueError("invalid repository")
        self.repo = repo
        self._closed_pr_cache = {}

    def api(self, endpoint):
        return json.loads(command(["gh", "api", f"repos/{self.repo}/{endpoint}"]))

    def releases(self):
        result = []
        for page in range(1, 4):
            rows = self.api(f"releases?per_page=100&page={page}")
            if not isinstance(rows, list):
                raise ValueError("invalid release inventory")
            result.extend(rows)
            if len(rows) < 100:
                break
        return result

    def tag_commit(self, tag):
        return self.api(f"commits/{quote(tag, safe='')}").get("sha")

    def pulls(self, sha):
        return self.api(f"commits/{sha}/pulls?per_page=100")

    def closed_pull_candidates(self, branch, sha):
        # GitHub's commit association can report only the PR that introduced
        # a commit to the default branch, especially after promotion. Query
        # a bounded, cached closed-PR inventory for the exact base/merge SHA.
        if branch not in ("develop", "master"):
            raise ValueError("invalid PR base")
        if branch not in self._closed_pr_cache:
            by_sha = {}
            complete = False
            for page in range(1, 4):
                try:
                    rows = self.api(f"pulls?state=closed&base={branch}&sort=updated&direction=desc&per_page=100&page={page}")
                    if not isinstance(rows, list) or len(rows) > 100:
                        raise ValueError("invalid closed PR response")
                except Exception:
                    break  # Keep already verified page candidates, not a coverage claim.
                for pr in rows:
                    if isinstance(pr, dict) and sha_ok(pr.get("merge_commit_sha")):
                        by_sha.setdefault(pr["merge_commit_sha"], []).append(pr)
                if len(rows) < 100:
                    complete = True
                    break
            self._closed_pr_cache[branch] = (by_sha, complete)
        by_sha, complete = self._closed_pr_cache[branch]
        return by_sha.get(sha, []), complete

    def manifest(self, tag):
        with tempfile.TemporaryDirectory(prefix="nova-notes-") as tmp:
            command(["gh", "release", "download", tag, "--repo", self.repo,
                     "--pattern", MANIFEST, "--dir", tmp])
            return read_file(Path(tmp) / MANIFEST)


class Git:
    def head(self):
        return command(["git", "rev-parse", "HEAD"]).strip()

    def chain(self, head):
        rows = command(["git", "rev-list", "--first-parent", f"--max-count={MAX_RANGE + 1}", head]).splitlines()
        if not rows or rows[0] != head or not all(sha_ok(row) for row in rows):
            raise ValueError("invalid first-parent history")
        return rows

    def tree(self, sha):
        return command(["git", "rev-parse", f"{sha}^{{tree}}"]).strip()

    def parents(self, sha):
        return command(["git", "show", "-s", "--format=%P", sha]).strip().split()

    def merge_base(self, a, b):
        return command(["git", "merge-base", a, b]).strip()


def previous_release(api, channel, version, chain):
    prefix = "dev-v" if channel == "develop" else "v"
    choices = []
    positions = {sha: idx for idx, sha in enumerate(chain)}
    releases = api.releases()
    for rel in releases:
        tag = rel.get("tag_name", "")
        if (not isinstance(tag, str) or not tag.startswith(prefix)
                or rel.get("draft") is not False or rel.get("prerelease") is not (channel == "develop")):
            continue
        v = tag[len(prefix):]
        if ver(v) and ver(v) < ver(version):
            choices.append((ver(v), v, tag))
    best = None
    for _, v, tag in sorted(choices, reverse=True)[:24]:
        try:
            commit = api.tag_commit(tag)
        except Exception:
            continue
        if commit in positions:
            key = (positions[commit], tuple(-x for x in ver(v)))
            if best is None or key < best[0]:
                best = (key, (v, commit, tag))
    return best[1] if best else None


def verified_pr(api, commit, branch):
    def exact(rows):
        if not isinstance(rows, list):
            raise ValueError("invalid PR response")
        found = []
        for pr in rows:
            if not isinstance(pr, dict):
                continue
            base = pr.get("base") or {}
            if (pr.get("state") == "closed" and pr.get("merged_at") and pr.get("merge_commit_sha") == commit
                    and base.get("ref") == branch and (base.get("repo") or {}).get("full_name") == api.repo
                    and type(pr.get("number")) is int and pr["number"] > 0):
                found.append(pr)
        if len(found) > 1:
            raise ValueError("ambiguous merged PR")
        return found[0] if found else None

    try:
        rows = api.pulls(commit)
    except Exception:
        rows = None
    if rows is not None:
        found = exact(rows)
        if found is not None:
            return found
    # A direct miss/failure alone is not proof of no original merged PR.
    candidates, complete = api.closed_pull_candidates(branch, commit)
    found = exact(candidates)
    if found is not None:
        return found
    if not complete:
        raise ValueError("closed PR inventory incomplete")
    return None


def promotion_range(git, api, commit, pr):
    head = pr.get("head") or {}
    if head.get("ref") != "develop" or (head.get("repo") or {}).get("full_name") != api.repo:
        return None
    parents = git.parents(commit)
    if len(parents) != 2 or git.tree(commit) != git.tree(parents[1]):
        raise ValueError("not a verified same-tree develop promotion")
    base = git.merge_base(parents[0], parents[1])
    if git.tree(parents[0]) != git.tree(base):
        # Even an exact second-parent tree can have removed independent
        # stable-only changes. The develop PR list cannot explain that delta.
        # Preserve the real outer author's summary, with explicit incomplete coverage.
        raise ValueError("stable-only changes not explained by develop merges")
    chain = git.chain(parents[1])
    if base not in chain:
        raise ValueError("promotion history not fully available")
    return list(reversed(chain[:chain.index(base)]))


def generate_history(api, git, channel, version, sha):
    if channel not in CHANNELS or not ver(version) or not sha_ok(sha) or git.head() != sha:
        raise ValueError("release source identity mismatch")
    chain = git.chain(sha)
    try:
        base = previous_release(api, channel, version, chain)
    except Exception:
        base = None
    previous = None
    if base:
        try:
            previous = manifest_notes(api.manifest(base[2]), channel, base[0], base[1])
        except Exception:
            pass
    entry = fallback_entry(version, sha, base)
    entry["rangeComplete"] = base is not None
    seen = {item["pr"] for e in (previous["entries"] if previous else []) for item in e["summaries"]}
    # If a historical baseline cannot be proved, show only the exact target
    # commit's registered PR rather than treating an arbitrary shallow log as coverage.
    commits = list(reversed(chain[:chain.index(base[1])])) if base else [sha]
    budget = MAX_RANGE

    def record(commit, branch, allow_promotion):
        nonlocal budget
        if budget <= 0:
            entry["rangeComplete"] = False
            return
        budget -= 1
        try:
            pr = verified_pr(api, commit, branch)
        except Exception:
            entry["rangeComplete"] = False
            entry["unknownCommits"] += 1
            return
        if pr is None:
            entry["unknownCommits"] += 1
            return
        if allow_promotion:
            try:
                expanded = promotion_range(git, api, commit, pr)
                if expanded is not None:
                    for source in expanded:
                        record(source, "develop", False)
                    return
            except Exception:
                # An explicit outer PR note can still be shown, but it does
                # not prove the underlying release scope is covered.
                entry["rangeComplete"] = False
        number = pr["number"]
        if number in seen:
            return
        seen.add(number)
        lines = summary(pr.get("body"))
        if not lines:
            entry["missingPrs"] += 1
        elif len(entry["summaries"]) >= MAX_PRS:
            entry["omittedPrs"] += 1
        else:
            entry["summaries"].append({"pr": number, "lines": lines})

    for commit in commits:
        record(commit, "develop" if channel == "develop" else "master", channel == "release")
    return history_with(channel, entry, previous)


def canonical_history(api, channel, version, sha):
    tag = tag_for(channel, version)
    if api.tag_commit(tag) != sha:
        return None
    return manifest_notes(api.manifest(tag), channel, version, sha)


def copy_for_platform(api, channel, version, sha, platform, path):
    try:
        notes = canonical_history(api, channel, version, sha)
    except Exception:
        notes = None
    if not platform:
        return notes
    # A platform draft retry must keep its already uploaded immutable
    # manifest. If canonical lookup failed temporarily, an exact same-source,
    # same-package prior note can be retained (never regenerate its history).
    # If the prior draft lacked notes, preserve that absence. An actual
    # conflict with available canonical notes is left to the existing guard.
    try:
        existing = api.manifest(f"{platform}-{tag_for(channel, version)}")
        local = read_file(path)
        old_base = {k: v for k, v in existing.items() if k != KEY}
        new_base = {k: v for k, v in local.items() if k != KEY}
        if old_base == new_base:
            if KEY not in existing:
                return None
            old = manifest_notes(existing, channel, version, sha)
            if old is not None and notes is None:
                return old
    except Exception:
        pass  # No existing draft manifest or optional lookup unavailable.
    return notes


def main():
    global DEADLINE
    DEADLINE = time.monotonic() + 45
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("action", choices=("generate", "copy", "check-pr"))
    p.add_argument("--manifest", type=Path)
    p.add_argument("--body-file", type=Path)
    p.add_argument("--channel", choices=CHANNELS)
    p.add_argument("--version")
    p.add_argument("--sha")
    p.add_argument("--repo")
    p.add_argument("--platform", choices=("linux", "macos"))
    p.add_argument("--event", type=Path)
    a = p.parse_args()
    if a.action == "check-pr":
        try:
            body = read_file(a.event).get("pull_request", {}).get("body")
            if not summary(body):
                print("::warning::建议在 PR 的 ## 更新日志 下提供 1–4 条简洁中文用户可见说明；未登记不会阻塞既有发布。")
        except Exception:
            print("::warning::无法读取 PR 更新日志说明。")
        return
    notes = None
    try:
        api = Github(a.repo)
        if a.action == "generate":
            notes = generate_history(api, Git(), a.channel, a.version, a.sha)
        else:
            notes = copy_for_platform(api, a.channel, a.version, a.sha, a.platform, a.manifest)
        if notes is not None and not attach_notes(a.manifest, a.channel, a.version, notes):
            notes = None
    except Exception as exc:
        # Notes are optional; never leak raw API/body/credential data and never
        # change the original update manifest on a failure.
        print(f"::warning::中文更新日志本次未生成（{type(exc).__name__}）；保留原更新包流程。")
        notes = None
    if notes is None:
        print("::warning::本版本中文更新日志缺失或无法验证。")
    if a.body_file:
        a.body_file.write_text(render_body(notes), encoding="utf-8")


if __name__ == "__main__":
    main()
