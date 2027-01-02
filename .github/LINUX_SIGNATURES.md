# Linux 预览发布签名

[linux-v0.1.0-preview.1](https://github.com/forwaryan/voiceport/releases/tag/linux-v0.1.0-preview.1) 的归档和校验清单分别签名，每份文件生成一个独立的 Sigstore bundle。签名证明本仓库 `main` 上的指定工作流认可这两份文件的字节。签名在发布后生成，无法证明归档由标签中的源码构建，也不覆盖安装说明。

## 下载后验证

等发布页提供两个 `.sigstore.json` 附件后，将它们与对应原件放在同一个空目录。用 [Cosign v3.1.7](https://github.com/sigstore/cosign/releases/tag/v3.1.7) 和 `sha256sum` 执行以下命令。Cosign 默认通过 Sigstore 信任根验证证书、签名和透明日志证据。请使用下方固定身份和签发方。

```bash
set -e
archive=VoicePort-linux-v0.1.0-preview.1-x86_64.tar.gz
sums=SHA256SUMS-Linux.txt
for file in "$archive" "$sums"; do
  cosign verify-blob --bundle "$file.sigstore.json" \
    --certificate-identity 'https://github.com/forwaryan/voiceport/.github/workflows/linux-preview-sign.yml@refs/heads/main' \
    --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' "$file"
done
printf '%s\n' \
  "c69b815a20789185bb51c7fa92654c0fa3cf715bb2b688a5322609fd881bf6cc  $archive" \
  "720550017136f777aadbc17889a21fb06a2e83099303d724b3d10c3b17ed6e4d  $sums" | sha256sum -c -
sha256sum -c "$sums"
```

在 Bash 脚本中执行整段命令。任一签名或摘要校验失败时停止安装。先验证清单自身，再让 `sha256sum` 读取其中的文件名。

## 维护者操作

合入 `main` 后，由仓库所有者在 Actions 中选择 [Sign Linux preview](workflows/linux-preview-sign.yml)，在 `main` 上手动运行。该公开仓库使用 GitHub Actions OIDC 和 Sigstore 公共服务，无需配置长期密钥。Cosign 的 `--yes` 接受 Sigstore 服务条款，签名记录会进入公开透明日志。[Sigstore CI 指南](https://docs.sigstore.dev/quickstart/quickstart-ci/)

工作流先检查公开预发布的 ID、标签指向的提交 `607049693d9e7e604a40190bcb4d7a83a42faf1a`、两份原件的固定摘要和清单内容，然后逐件签名并验签。运行成功后，从对应 run 和 attempt 的 `linux-preview-signatures-*` 制品下载两个 bundle。制品保留 7 天。

发布前重新下载公开原件，按上面的命令复验。由维护者手动将两个 bundle 作为新附件添加到原预发布，随后从发布页重新下载四个文件并复验。遇到同名附件或运行结果不明时，先核对现有附件和透明日志记录。

签署新版本时，通过评审更新工作流中的发布 ID、标签、提交、归档名称、两份摘要和制品路径，并为该版本记录相应的验证命令。工作流接受固定版本的两份文件，无运行时输入。
