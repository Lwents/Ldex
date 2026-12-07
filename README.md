# Ldex

Bản riêng, dựa trên [openai/codex](https://github.com/openai/codex) (Apache-2.0, xem `LICENSE` và `NOTICE`).

## Build

GitHub → Actions → **build** → Run workflow (hoặc `gh workflow run build.yml -R Lwents/Ldex`).
Xong sẽ có file `ldex.tgz` trong Releases.

## Cài / cập nhật (Windows x64)

```powershell
gh release download -R Lwents/Ldex -p ldex.tgz -D $env:TEMP --clobber
npm install -g "$env:TEMP\ldex.tgz"
ldex
```
