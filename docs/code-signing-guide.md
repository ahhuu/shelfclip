# ShelfClip Windows 代码签名与误报治理指南

> 适用范围：ShelfClip v0.1.0 及后续公开发布版本（NSIS 标准包与离线 WebView2 变体）。

## 1. 为什么需要代码签名？

ShelfClip 具备以下正常桌面效率工具特征，在**未签名**情况下极易触发 Windows SmartScreen “Windows 已保护你的电脑” 拦截或杀毒软件启发式误报：

- 后台常驻监听剪贴板变更（`AddClipboardFormatListener`）；
- 注册全局快捷键（`RegisterHotKey`）；
- 执行无感粘贴模拟按键（`SendInput`）；
- 以单文件 NSIS 安装包形式分发并解压执行。

对 **`shelfclip.exe` 主程序与 NSIS 安装包（及卸载程序）** 执行合法的 Authenticode SHA-256 代码签名与 RFC 3161 时间戳签名，是建立发行者信誉、降低拦截率的核心手段。

---

## 2. 证书与签名方案对比

| 方案 | 适用对象 | 年费量级（参考） | SmartScreen 即时信誉 | 优缺点 |
| --- | --- | --- | --- | --- |
| **Azure Trusted Signing**（推荐） | 独立开发者 / 中小团队（支持个人认证） | 约 $9.99/月 | 快（微软云原生信誉积累快） | **优点**：无需实体 USB Key，CI/CD 原生集成，按月低成本。<br>**缺点**：需 Azure 账号并完成身份核验，部分地区/个人资质审核要求较严格。 |
| **OV 代码签名证书**（如 DigiCert / Sectigo / SSL.com） | 企业或具备实体资质的团队 | 约 $200–$400/年 | 需累积下载量建立信誉 | **优点**：通用性强，支持常见 CA。<br>**缺点**：新规要求私钥存于 FIPS 硬件令牌或云 HSM，CI 集成复杂度较高。 |
| **EV 代码签名证书** | 商业发行团队 | 约 $400–$700/年 | 较好（仍随微软政策逐步与云信誉并轨） | **优点**：企业级强验证，历史 SmartScreen 通过率高。<br>**缺点**：价格最高，强制硬件令牌或云 HSM，审核周期长。 |

> 建议：若满足 Azure Trusted Signing 开通条件，优先选择 **Azure Trusted Signing**；否则在需要面向企业客户大规模分发时选用 **OV/EV 云 HSM** 方案。

---

## 3. Tauri v2 签名配置

### 3.1 使用系统证书存储 / 硬件令牌（OV / EV）

在 `src-tauri/tauri.conf.json` 的 `bundle.windows` 中补充以下字段（切勿提交任何私钥或口令到仓库）：

```json
{
  "bundle": {
    "windows": {
      "certificateThumbprint": "<40 位 SHA-1 证书指纹>",
      "digestAlgorithm": "sha256",
      "timestampUrl": "http://timestamp.digicert.com",
      "tsp": true
    }
  }
}
```

### 3.2 使用自定义签名命令（Azure Trusted Signing / 云 HSM）

Tauri v2 支持通过 `signCommand` 调用外部签名工具（`%1` 会被替换为待签名文件路径）：

```json
{
  "bundle": {
    "windows": {
      "digestAlgorithm": "sha256",
      "signCommand": "trusted-signing-cli -e https://<region>.codesigning.azure.net -a <account-name> -c <cert-profile> -d \"ShelfClip\" -du \"https://github.com/<org>/shelfclip\" %1"
    }
  }
}
```

> 说明：不要在本地默认 `tauri.conf.json` 中硬编码未签名的占位 `certificateThumbprint`，否则未插入硬件令牌时会中断本地 `tauri build`。建议单独维护 `src-tauri/tauri.sign.conf.json`，发布时使用 `npx tauri build --config src-tauri/tauri.sign.conf.json` 合并注入。

---

## 4. GitHub Actions CI 发布签名流程模板

```yaml
name: Release Windows

on:
  push:
    tags:
      - "v*"

jobs:
  build-windows:
    runs-on: windows-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with:
          node-version: "22"
          cache: "npm"
      - uses: dtolnay/rust-toolchain@stable
        with:
          targets: x86_64-pc-windows-msvc

      - name: 安装前端依赖
        run: npm ci

      - name: 配置 Azure 登录与签名工具
        uses: azure/login@v2
        with:
          client-id: ${{ secrets.AZURE_CLIENT_ID }}
          tenant-id: ${{ secrets.AZURE_TENANT_ID }}
          subscription-id: ${{ secrets.AZURE_SUBSCRIPTION_ID }}

      - name: 构建并签名标准 NSIS 安装包
        run: npx tauri build --config src-tauri/tauri.sign.conf.json
        env:
          TAURI_SIGNING_PROFILE: ${{ secrets.AZURE_SIGN_PROFILE }}

      - name: 验证 Authenticode 签名
        shell: pwsh
        run: |
          $exe = Get-ChildItem src-tauri/target/release/bundle/nsis/*-setup.exe | Select-Object -First 1
          $sig = Get-AuthenticodeSignature $exe.FullName
          if ($sig.Status -ne "Valid") { throw "签名校验失败: $($sig.Status)" }
```

---

## 5. 降低 SmartScreen 与杀软误报检查清单

发布每个公开版本前，建议逐项确认：

1. **同时签主程序与安装包**：确保 `shelfclip.exe` 与 `ShelfClip_<version>_x64-setup.exe` 均有有效 SHA-256 签名与时间戳（时间戳保证证书过期后历史版本依然有效）。
2. **保持 `currentUser` 安装模式**：当前配置无需 UAC 提权即可安装到用户目录，可明显降低敏感行为评分。
3. **禁止使用 UPX 等加壳压缩**：已通过 Cargo `strip = true`、`lto = "thin"` 与 NSIS `lzma` 控制体积，不要额外加壳，以免触发高危启发式误报。
4. **保持版本元信息完整**：维护 `Cargo.toml` / `tauri.conf.json` 中的 `productName`、`version`、`description` 与 `identifier`，避免空白 PE 版本资源。
5. **发布前 VirusTotal 预检**：上传最终安装包检测主流引擎；若出现误报，直接通过官方渠道提交白名单复核：
   - Microsoft Defender Security Intelligence：<https://www.microsoft.com/en-us/wdsi/filesubmission>
6. **固定下载源与校验和**：在 Release 页面附带安装包 `SHA256SUMS.txt`，引导用户核验文件完整性（ShelfClip 不内置静默自动更新器）。
