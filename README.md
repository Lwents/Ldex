# Ldex

Bản riêng, dựa trên [openai/codex](https://github.com/openai/codex) (Apache-2.0, xem `LICENSE` và `NOTICE`).

## Build

GitHub → Actions → **build** → Run workflow (hoặc `gh workflow run build.yml -R Lwents/Ldex`).
Xong sẽ có file `ldex.tgz` trong Releases.

## Cài / cập nhật (Windows x64)

```powershell
npm install -g https://github.com/Lwents/Ldex/releases/latest/download/ldex.tgz
ldex
```

Trong `ldex`, gõ `/proxy` để nhập URL proxy, API key và model; `/proxy off` để bỏ.
