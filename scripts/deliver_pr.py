#!/usr/bin/env python3
"""Verify one VoicePort source branch and synchronize its opted-in PR description."""

import argparse
import fcntl
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import urlencode

REPO = 'forwaryan/voiceport'
ORIGINS = {f'{host}/{REPO}{suffix}' for host in ('https://github.com', 'ssh://git@github.com')
           for suffix in ('', '.git')} | {f'git@github.com:{REPO}.git'}
PULLS = f'repos/{REPO}/pulls'
MAIN = 'refs/heads/main'
SHA = re.compile('[0-9a-f]{40}')
BEGIN = '<!-- voiceport:delivery -->'
END = '<!-- /voiceport:delivery -->'
SIGNATURE = '🤖 Generated with [Claude Code](https://claude.com/claude-code)'


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(*argv, data=None):
    result = subprocess.run(argv, input=data, capture_output=True, timeout=90)
    if result.returncode:
        command = ' '.join(argv[:2])
        if argv[0] == 'gh':
            status = re.match(rb'HTTP/\S+ (\d{3})', result.stdout)
            command += ' ' + argv[argv.index('--method') + 1]
            command += ' HTTP ' + (status[1].decode() if status else '未知')
        raise ValueError(f'{command} 退出码 {result.returncode}')
    return result.stdout


def git(*args):
    return run('git', *args).decode().rstrip('\n')


def local(args):
    require(git('symbolic-ref', 'HEAD') == args.ref and git('rev-parse', 'HEAD') == args.head,
            '本地分支或 HEAD 不匹配')
    for flags in ((), ('--push',)):
        require(git('remote', 'get-url', *flags, '--all', 'origin') in ORIGINS,
                'origin 必须只有一个指向目标仓库的读写地址')


def remote(args):
    local(args)
    refs = {}
    for line in git('ls-remote', '--refs', 'origin', MAIN, args.ref).splitlines():
        oid, ref = line.split('\t')
        require(ref in (MAIN, args.ref) and ref not in refs and SHA.fullmatch(oid),
                '远端引用不精确或重复')
        refs[ref] = oid
    require(MAIN in refs and (args.base is None or refs[MAIN] == args.base), '远端 main 缺失或变更')
    return refs[MAIN], refs.get(args.ref)


def api(path, method='GET', **fields):
    argv = ['gh', 'api', '--hostname', 'github.com', '--include', '--method', method, path]
    data = None
    if fields:
        data = json.dumps(fields, ensure_ascii=False).encode()
        argv.extend(['--input', '-', '-H', 'Content-Type: application/json',
                     '-H', f'Content-Length: {len(data)}'])
    raw = run(*argv, data=data).decode().replace('\r\n', '\n')
    headers, payload = raw.split('\n\n', 1)
    require(headers.split()[1] in ('200', '201'), 'GitHub 响应状态异常')
    tags = re.findall(r'^etag: (.+)$', headers, re.I | re.M)
    return json.loads(payload), tags[0] if len(tags) == 1 else None


def check_repository():
    repo, _ = api(f'repos/{REPO}')
    require(repo['full_name'] == REPO and repo['default_branch'] == 'main', 'GitHub 仓库或目标分支不符')


def pull(args, oid, *, updating=False):
    pr, etag = api(f'{PULLS}/{args.pr}')
    require(pr['number'] == args.pr and pr['state'] == 'open' and
            pr['html_url'] == f'https://github.com/{REPO}/pull/{args.pr}', 'PR 身份或状态不符')
    for side, branch in (('head', args.branch), ('base', 'main')):
        ref = pr[side]
        require(ref['repo']['full_name'] == REPO and ref['ref'] == branch, f'PR {side} 仓库或分支不符')
    require(pr['head']['sha'] == oid, 'PR head 提交不符')
    base = pr['base']['sha']
    if base != args.base:
        require(updating and pr['draft'] is False and SHA.fullmatch(base), 'PR base 提交不符')
        # GitHub can keep the previous merge's base SHA until the PR head advances.
        require(git('--no-replace-objects', 'cat-file', '-t', base) == 'commit', 'PR base 不是提交')
        for ancestor, tip in ((base, args.base), (args.base, args.head), (oid, args.head)):
            git('--no-replace-objects', 'merge-base', '--is-ancestor', ancestor, tip)
        live, _ = api(f'repos/{REPO}/git/ref/heads/main')
        require(live['ref'] == MAIN and live['object']['type'] == 'commit' and
                live['object']['sha'] == args.base, 'GitHub main 与指定基线不符')
    return pr['body'], etag, base


def summary(args):
    tree = git('rev-parse', '--verify', args.head + '^{tree}')
    require(len(git('merge-base', '--all', args.base, args.head).splitlines()) == 1,
            '无法唯一确定共同祖先')
    data = run('git', 'diff', '--numstat', '-z', '--find-renames', '--no-ext-diff',
               f'{args.base}...{args.head}', '--')
    require(data.endswith(b'\0'), '没有可交付差异或统计不完整')
    entries = iter(data[:-1].split(b'\0'))
    files = added = deleted = binary = 0
    for entry in entries:
        plus, minus, path = entry.split(b'\t', 2)
        if not path:  # With -z a rename has two additional NUL-delimited paths.
            require(next(entries, None) and next(entries, None), '重命名统计不完整')
        files += 1
        if plus == minus == b'-':
            binary += 1
        else:
            added += int(plus)
            deleted += int(minus)
    return (f'## 交付版本\n\n- base `main` `{args.base}`\n- head `{args.branch}` `{args.head}`\n'
            f'- 树类型为 source HEAD，Git tree `{tree}`\n'
            f'- `base...head` 共 {files} 个文件（含 {binary} 个二进制文件），'
            f'新增 {added} 行，删除 {deleted} 行，合计 {added + deleted} 行\n- 验证范围　')


def render(body, version, scope):
    require(body.rstrip('\r\n').split('\n')[-1] == SIGNATURE and body.count('voiceport:delivery') == 2,
            '缺少署名或唯一受管段')
    match = re.search(rf'^{re.escape(BEGIN)}(\r?\n)(.*?)^{re.escape(END)}\r?$', body, re.M | re.S)
    require(match, '受管标记必须独占一行且顺序正确')
    newline, previous = match.groups()
    if previous:
        seal, _, content = previous.replace('\r\n', '\n').partition('\n')
        require(seal == checksum(content), '受管段被人工修改，需先解决冲突')
        if scope is None and content.startswith(version):
            return body
    content = version + (scope or '当前版本待验证') + '\n'
    section = (checksum(content) + '\n' + content).replace('\n', newline)
    return body[:match.start(2)] + section + body[match.end(2):]


def checksum(content):
    return '<!-- sha256=' + hashlib.sha256(content.encode()).hexdigest() + ' -->'


def deliver(args):
    require(SHA.fullmatch(args.head), '须指定完整 head SHA')
    require(args.base is None or SHA.fullmatch(args.base), '提供 --base 时须指定完整 base SHA')
    require(args.branch not in ('main', 'HEAD') and not args.branch.startswith(('-', 'refs/'))
            and '`' not in args.branch, '只允许指定工作分支短名')
    args.ref = 'refs/heads/' + args.branch
    git('check-ref-format', args.ref)
    if args.scope is not None:
        require(args.base and args.scope.strip() and args.scope.splitlines() == [args.scope] and
                'voiceport:delivery' not in args.scope, '验证范围须为单行并显式指定 --base')
    pinned = args.base is not None
    args.base, old = remote(args)
    if args.draft:
        check_repository()
        query = urlencode({'state': 'open', 'head': f'{REPO.split("/")[0]}:{args.branch}'})
        found, _ = api(f'{PULLS}?{query}')
        require(isinstance(found, list) and len(found) <= 1, '工作分支对应多个 PR')
        if found:
            args.pr = found[0]['number']
            require(old == args.head and found[0]['draft'] is True and found[0]['title'] == args.draft,
                    '已有 PR，核对后用 --pr 指定')
    if args.pr:
        require(old, '远端工作分支不存在')
        updating = args.push and pinned and not args.draft and old != args.head
        existing, tag, prior_base = pull(args, old, updating=updating)
    version = summary(args)
    source = args.body_file.read_bytes().decode() if args.draft else existing
    desired = render(source, version, args.scope)
    if args.draft and args.pr:
        require(existing == desired, '已有 PR 正文不同，核对后用 --pr 指定')

    if old != args.head:
        require(args.push, '远端工作分支尚未指向预期提交')
        # A full same-name ref has no shell refspec interpolation. Reject configured remapping.
        config = git('config', '--name-only', '--get-regexp', '^remote\\.origin\\.')
        require(not {'remote.origin.push', 'remote.origin.mirror'}.intersection(config.splitlines()),
                '拒绝自定义推送映射或镜像')
        if args.pr:
            require(tag and pull(args, old, updating=updating) == (existing, tag, prior_base),
                    '推送前 PR 已变更或缺少 ETag')
        require(remote(args)[1] == old, '推送前远端工作分支变更')
        git('push', '--no-follow-tags', '--recurse-submodules=no', 'origin', args.ref)
        if args.pr:
            require(remote(args)[1] == args.head, '推送后远端工作分支不匹配')
            current, tag, _ = pull(args, args.head)
            require(existing == current, '推送期间 PR 正文并发变化')
    if not args.pr:
        require(args.push, '草稿尚未创建')
        check_repository()
        require(remote(args)[1] == args.head, '创建草稿前远端工作分支不匹配')
        created, _ = api(PULLS, 'POST', title=args.draft, head=args.branch, base='main',
                         draft=True, body=desired)
        require(created['draft'] is True, '未创建草稿')
        args.pr = created['number']
    elif desired != existing:
        require(args.push or args.sync, '引用已核对，正文待同步')
        # GitHub rejects If-Match on PATCH /pulls. Compare fresh snapshots under the writer lock.
        require(tag and pull(args, args.head) == (existing, tag, args.base), 'PR 已变更或缺少 ETag')
        require(remote(args)[1] == args.head, '写入前工作分支变更')
        api(f'{PULLS}/{args.pr}', 'PATCH', body=desired)
    require(pull(args, args.head)[0] == desired, 'PR 正文读回不一致')
    require(remote(args)[1] == args.head, '远端工作分支在交付时变化')
    print(f'https://github.com/{REPO}/pull/{args.pr} base={args.base} head={args.head} 正文已核对')


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--branch', required=True)
    parser.add_argument('--head', required=True)
    parser.add_argument('--base', help='预期 main 完整 SHA')
    parser.add_argument('--scope', help='该 base 和 head 的公开验证范围与结果')
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument('--pr', type=int)
    target.add_argument('--draft', metavar='TITLE')
    parser.add_argument('--body-file', type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--push', action='store_true', help='允许推工作分支并建草稿或同步说明')
    mode.add_argument('--sync', action='store_true', help='只允许同步已有 PR 说明')
    args = parser.parse_args()
    if bool(args.draft) != bool(args.body_file) or not (args.draft or (args.pr or 0) > 0):
        parser.error('须提供 --pr 正整数或同时提供 --draft 和 --body-file')
    try:
        if args.push or args.sync:
            lock = Path(git('rev-parse', '--git-common-dir')) / 'voiceport-delivery.lock'
            with lock.open('a') as writer:
                fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
                deliver(args)
        else:
            deliver(args)
    except (ValueError, OSError, KeyError, TypeError, IndexError, AttributeError, subprocess.TimeoutExpired) as error:
        print(f'交付未确认（{error}）。勿重复写入，先去掉 --push/--sync 只读核对。', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
