# cs Windows 一鍵安裝腳本
# 用法（PowerShell）：
#   irm https://raw.githubusercontent.com/123hi123/cs/main/install.ps1 | iex
# 下載預編譯 exe 到 %LOCALAPPDATA%\Programs\cs，並把該目錄加進使用者 PATH。
$ErrorActionPreference = "Stop"

$Repo = "123hi123/cs"
$BinDir = Join-Path $env:LOCALAPPDATA "Programs\cs"
$Target = Join-Path $BinDir "cs.exe"
$Url = "https://github.com/$Repo/releases/latest/download/cs-x86_64-windows.exe"

if ([System.Environment]::Is64BitOperatingSystem -eq $false) {
    Write-Error "只提供 x86_64 的預編譯 binary。請安裝 Rust 後執行：cargo install --git https://github.com/$Repo"
}

# 偵測名稱衝突：PATH 上已有非本工具的 cs
$existing = Get-Command cs -ErrorAction SilentlyContinue
if ($existing -and $existing.Source -ne $Target) {
    $isOurs = $false
    try {
        $ver = & $existing.Source --version 2>$null
        if ($ver -match '^cs ') { $isOurs = $true }
    } catch {}
    if (-not $isOurs) {
        Write-Host "⚠ 偵測到 'cs' 名稱衝突：$($existing.Source)（$($existing.CommandType)）"
        $ans = Read-Host "仍要安裝嗎？安裝後請確認 PATH 順序讓 $Target 優先 (y/N)"
        if ($ans -notin @("y", "Y", "yes")) {
            # irm|iex 情境下不能用 exit：會關閉使用者整個 PowerShell 視窗
            Write-Host "已取消安裝。"
            return
        }
    }
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
$Tmp = Join-Path $BinDir "cs.exe.download"
Write-Host "下載 $Url ..."
Invoke-WebRequest -Uri $Url -OutFile $Tmp -UseBasicParsing
Move-Item -Force $Tmp $Target

# 把安裝目錄加進使用者 PATH（已在就跳過）
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (($userPath -split ";") -notcontains $BinDir) {
    [Environment]::SetEnvironmentVariable("Path", "$userPath;$BinDir", "User")
    $env:Path = "$env:Path;$BinDir"
    Write-Host "✔ 已把 $BinDir 加進使用者 PATH"
}

# shell 整合：cs t（終端限定切換）、cs token 需要 wrapper 才能改目前 session 的環境。
# 同時寫進 Windows PowerShell 5.1 與 pwsh 7 的 profile（兩者是不同檔案），
# 內容保持純 ASCII：PS 5.1 的 Add-Content 預設 ANSI 編碼，中文會寫壞。
$Docs = [Environment]::GetFolderPath("MyDocuments")
$InitBlock = "`n# cs shell-init integration (cs t terminal-scoped switching, cs token)`nif (Get-Command cs -CommandType Application -ErrorAction SilentlyContinue) { cs shell-init powershell | Out-String | Invoke-Expression }"
foreach ($Pf in @((Join-Path $Docs "WindowsPowerShell\profile.ps1"), (Join-Path $Docs "PowerShell\profile.ps1"))) {
    New-Item -ItemType Directory -Force -Path (Split-Path $Pf) | Out-Null
    if (-not (Test-Path $Pf) -or -not (Select-String -Path $Pf -Pattern 'cs shell-init' -Quiet)) {
        Add-Content -Path $Pf -Value $InitBlock
        Write-Host "✔ 已把 shell 整合加進 $Pf（cs t 終端限定切換、cs token 需要；含 claude wrapper）"
    }
}

Write-Host "✔ 已安裝 cs 到 $Target"
Write-Host "執行 cs 開始使用（第一次會請你確認 settings.json 路徑，Windows 預設 $env:USERPROFILE\.claude\settings.json）"
Write-Host "（若目前視窗找不到 cs，開一個新的 PowerShell 視窗即可）"
