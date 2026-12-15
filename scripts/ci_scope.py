#!/usr/bin/env python3
"""Select the CI scope from a complete local Git diff, defaulting to full checks."""

from functools import lru_cache
from html.parser import HTMLParser
import json
import os
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
DOC_SUFFIXES = {'.md', '.png', '.webp', '.svg', '.jpg', '.jpeg', '.gif'}
# Other Markdown may be a build input, e.g. the CLI embeds TRANSCRIPTION_PLUGINS.md.
PROCESS_DOCS = {'docs/LOOP_METHODS.md', 'docs/LOOP_LESSONS.md'}
SHA = re.compile(r'[0-9a-f]{40}')


def git(repo, *args):
    return subprocess.run(
        ['git', *args], cwd=repo, check=True, capture_output=True, timeout=60,
    ).stdout


def documentation_changes(repo, base):
    """Return the complete eligible path set, or an empty set for full CI."""
    # HEAD is the actual checkout (normally the PR merge). A rename must leave
    # a deletion, even between two allowed paths. Include submodule changes.
    raw = git(repo, 'diff', '--raw', '--no-abbrev', '--no-renames', '--no-ext-diff',
              '--ignore-submodules=none', '-z', base, 'HEAD', '--')
    fields = raw.split(b'\0')
    if fields.pop() or len(fields) % 2:
        return set()
    paths = set()
    for header, name in zip(fields[::2], fields[1::2]):
        path = os.fsdecode(name)
        modified = re.fullmatch(rb':100644 100644 [0-9a-f]{40} [0-9a-f]{40} M', header)
        added = re.fullmatch(rb':000000 100644 0{40} [0-9a-f]{40} A', header)
        gallery = path.startswith('docs/images/') and PurePosixPath(path).suffix in DOC_SUFFIXES
        if path in PROCESS_DOCS:
            if not modified:
                return set()
        elif not (path == 'README.md' or gallery) or not (modified or added):
            return set()
        paths.add(path)
    return paths


def scope(event_name, event, repo=ROOT):
    # Always fully validate main, including documentation merges. Only PRs use
    # the fast path, and the existing required job still runs and reports scope.
    if event_name != 'pull_request':
        return True, '', 'non-PR event'
    try:
        base = event['pull_request']['base']['sha']
        if not isinstance(base, str) or not SHA.fullmatch(base):
            return True, '', 'invalid base commit'
        try:
            kind = git(repo, 'cat-file', '-t', base)
        except subprocess.CalledProcessError:
            # Checkout is intentionally shallow. Fetch only the exact base.
            git(repo, 'fetch', '--no-tags', '--depth=1', 'origin', base)
            kind = git(repo, 'cat-file', '-t', base)
        if kind != b'commit\n':
            return True, '', 'invalid base commit'
        if not documentation_changes(repo, base):
            return True, base, 'code, configuration, unknown input, or empty diff'
        return False, base, 'documentation-only PR'
    except (KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f'CI scope unavailable; running all checks: {error}', file=sys.stderr)
        return True, '', 'scope could not be established'


def render_markdown(data):
    """Use the macOS runner's CommonMark parser offline, with raw HTML disabled."""
    # Scope selection and non-documentation checks do not need the native parser.
    import ctypes
    from ctypes.util import find_library

    library = find_library('cmark-gfm')
    if not library:
        sys.exit('Markdown validation requires libcmark-gfm')
    render = ctypes.CDLL(library).cmark_markdown_to_html
    render.argtypes = [ctypes.c_char_p, ctypes.c_size_t, ctypes.c_int]
    # Keep the original pointer so we can release the caller-owned buffer.
    render.restype = ctypes.c_void_p
    free = ctypes.CDLL(None).free
    free.argtypes = [ctypes.c_void_p]
    free.restype = None
    result = render(data, len(data), 0)
    if not result:
        sys.exit('Could not render Markdown')
    try:
        return ctypes.string_at(result).decode()
    finally:
        free(result)


class MarkdownDocument(HTMLParser):
    """Collect destinations and heading text from rendered Markdown, never code examples."""

    def __init__(self, data):
        super().__init__()
        self.links = []
        self.anchors = set()
        self.heading = None
        self.feed(render_markdown(data))
        self.close()

    def handle_starttag(self, tag, attrs):
        if tag in ('a', 'img'):
            self.links.append(dict(attrs)['href' if tag == 'a' else 'src'])
        elif re.fullmatch('h[1-6]', tag):
            self.heading = []

    def handle_data(self, data):
        if self.heading is not None:
            self.heading.append(data)

    def handle_endtag(self, tag):
        if self.heading is None or not re.fullmatch('h[1-6]', tag):
            return
        text = ''.join(self.heading).strip().lower()
        self.heading = None
        slug = re.sub(r'[^\w -]', '', text).replace(' ', '-')
        anchor = slug
        index = 0
        while anchor in self.anchors:
            index += 1
            anchor = f'{slug}-{index}'
        self.anchors.add(anchor)


def check_process_links(repo, base):
    paths = documentation_changes(repo, base)
    if not paths:
        sys.exit('Cannot confirm documentation-only diff')
    if not paths & PROCESS_DOCS:
        return

    # Read the same Git tree as scope selection. This also enforces exact case
    # on macOS and avoids following symlinks or accepting untracked files.
    files = set()
    for entry in git(repo, 'ls-tree', '-rz', 'HEAD').split(b'\0'):
        if entry.startswith(b'100'):
            files.add(os.fsdecode(entry.split(b'\t', 1)[1]))

    @lru_cache(maxsize=None)
    def document(path):
        return MarkdownDocument(git(repo, 'cat-file', 'blob', 'HEAD:' + path))

    # The two documents reference each other. An unchanged link can break
    # when a PR only renames the heading in its destination.
    for source in sorted(PROCESS_DOCS):
        current = document(source)
        if not current.anchors:
            sys.exit(f'{source}: missing Markdown heading')
        count = 0
        for link in current.links:
            url = urlsplit(link)
            if url.scheme or url.netloc:
                continue
            target = posixpath.normpath(posixpath.join('docs', unquote(url.path))) if url.path else source
            if target not in files:
                sys.exit(f'{source}: missing local file {unquote(link)!r}')
            if url.fragment and target.endswith('.md') and unquote(url.fragment) not in document(target).anchors:
                sys.exit(f'{source}: missing Markdown anchor {unquote(link)!r}')
            count += 1
        print(f'{source}: checked {count} local links')


def main():
    if sys.argv[1:]:
        # Validation failures must fail the job, outside the scope fallback.
        if len(sys.argv) != 3 or sys.argv[1] != '--check-links' or not SHA.fullmatch(sys.argv[2]):
            sys.exit('Usage: ci_scope.py [--check-links BASE_SHA]')
        return check_process_links(ROOT, sys.argv[2])
    try:
        with open(os.environ['GITHUB_EVENT_PATH'], encoding='utf-8') as source:
            event = json.load(source)
        full, base, reason = scope(os.environ.get('GITHUB_EVENT_NAME', ''), event)
    except (KeyError, OSError, ValueError, TypeError) as error:
        print(f'CI event unavailable; running all checks: {error}', file=sys.stderr)
        full, base, reason = True, '', 'event could not be established'
    print(f'full={str(full).lower()}')
    print(f'base={base}')
    print(f'reason={reason}')


if __name__ == '__main__':
    main()
