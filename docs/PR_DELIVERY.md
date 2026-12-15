# 工作分支推送与 PR 说明同步

从仓库根运行 `python3 -I scripts/deliver_pr.py`，只支持 `forwaryan/voiceport` 同仓工作分支到 `main`。先确认分支和正文的独占写入权，核准完整提交及待公开文字。需要本地已有目标提交和完整共同历史、唯一的 GitHub `origin` 读写地址和已登录的 `gh`。参见[交付与验收](LOOP_METHODS.md#pr-范围与规模)。

初次建草稿时，在 UTF-8 正文文件中保留人工说明，加入以下两行空标记并以署名结尾。已有 PR 也可由作者手工加入空标记。把与版本无关的背景放在标记外，工具不会清理外部的历史结论。

```markdown
<!-- voiceport:delivery -->
<!-- /voiceport:delivery -->

🤖 Generated with [Claude Code](https://claude.com/claude-code)
```

将示例中的 `BRANCH`、`HEAD_SHA`、`BASE_SHA` 和 `NUMBER` 换成核准的分支短名、完整提交和 PR 号。仅在获准写入时加 `--push` 或 `--sync`。

```sh
python3 -I scripts/deliver_pr.py --branch BRANCH --head HEAD_SHA --draft '中文标题' --body-file body.md --push
python3 -I scripts/deliver_pr.py --branch BRANCH --head HEAD_SHA --pr NUMBER --push
python3 -I scripts/deliver_pr.py --branch BRANCH --head HEAD_SHA --pr NUMBER
python3 -I scripts/deliver_pr.py --branch BRANCH --head HEAD_SHA --pr NUMBER --sync --base BASE_SHA --scope '填写本版实测结果和未验项'
```

- `--push` 只普通推送同名工作分支。已在远端的提交跳过推送。草稿按工作分支查重，即使跳过推送，创建前也会重核仓库、本地分支和 HEAD、远端 `main` 与工作分支。版本变化或无法确认时停止创建。后续更新明确指定 `--pr`。`--sync` 只同步已有 PR 的受管段。
- 不带写入选项仅核对。非零退出表示未确认，可能已写入。保留原始回执，先去掉写入选项按原参数读回。引用一致、仅正文待同步时再用 `--pr NUMBER --sync`。正文或标记冲突交作者处理，勿盲重发。
- 工具记录 source HEAD 的 Git tree，按 `base...head` 统计。只有省略 `--base` 才自动读取远端基线。显式传入时须与 `--head` 一样使用完整的 40 位小写十六进制 SHA，空值也会被拒绝。`--scope` 是人工提供的单行公开证据摘要，须同时给 `--base`。base 或 head 变化后默认待验证。Actions 实际检出和独评另核，不从源树推断。
- 只改唯一完整的受管段。同一 Git 仓库的各 worktree 用 `flock` 互斥写入（需 macOS 或 Linux）。同步前先复核正文与 ETag，再核对分支引用，任一变化即停。GitHub 的 PR 更新接口拒绝 `If-Match`，各次读取与写入无法组成原子操作。外部写者在最后读取后仍可能改动正文或引用。创建或同步后会逐字读回并复核引用，发现漂移即报未确认，写入可能已生效。

离线测试用 `python3 -I -m unittest discover -s Tests/LoopTests -p test_deliver_pr.py -v`。
