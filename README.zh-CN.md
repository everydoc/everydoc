[English](README.md) | 简体中文

# EveryDoc - Excel / Word / PDF / PPT 文档全文搜索系统

---

## 📖 项目简介

EveryDoc 是一个 Rust 实现的专为 Windows 设计的**Excel / Word / PPT / PDF 全文搜索工具**，结合 Everything 的毫秒级文件扫描能力、Tantivy 的高性能全文索引和 Tesseract OCR 的文本提取技术，实现了**秒级搜索海量文档内容**。

> 本项目由 wilon 设计功能、技术选型，具体代码全部由 AI 编写，感谢 Claude、ChatGPT、DeepSeek 等优秀大模型。

### 支持的文件类型

- **默认支持**：Excel / Word / PPT / PDF
- **PDF**：支持 OCR 提取文本后全文搜索，可配置 OCR 语言（简中/繁中/英文等）

    下载语言：https://github.com/tesseract-ocr/tessdata
    放入：everydoc安装目录\tesseract\tessdata
    程序-设置-更换OCR语言

- **扩展配置**：支持不索引某类型文档，如不需要搜索 PDF 文档；支持自定义文本文档读取，如 txt、md 等；支持自定义文档读取，可配置任意类型自定义读取；

    程序-设置-提取配置
    增加自定义读取配置，如扩展名 `tar.gz`，命令 `python extract_tar.py {}` 需要配置好环境确保能够调用。
    调试：用数据库工具打开 `根目录:\.everydoc_index\metadata.db` 文件，查看索引数据。

### 搜索语法说明

本索引使用字符级 1-gram 分词（`ngram1`）+ Tantivy QueryParser，并默认开启 `conjunction_by_default`（空格 = AND）。

| 场景 | 写法 | 示例 |
|------|------|------|
| 普通关键词 | 直接输入 | `0758` |
| 带特殊符号（`:` `/` `.` `+` `-` 等） | 加双引号 | `"https://github.com/"` |
| 多个条件都必须出现 | 空格 或 `AND` 或 `+A +B` | `weilo g` |
| 任一条件出现即可 | `OR` | `weilo OR g` |
| 排除某些内容 | `-` 或 `NOT` | `weilo -error` |
| 精确连续子串 | 双引号 | `"weilog"` |
| 只搜文件名 | `title:` | `title:report` |
| 只搜内容 | `content:` | `content:"error"` |
| 只搜路径 | `path_text:` | `path_text:src` |

**不可用**：`*` / `?` 通配符、`~` 模糊搜索、正则（当前分词方案不支持）。

**核心原则**：有特殊字符就加双引号，普通搜索用空格即可。

## 🚀 安装使用

### 前置要求

1. **Windows 操作系统** （Windows 10+）
2. **Everything** （必须）
   - 下载地址：https://www.voidtools.com/zh-cn/
   - 安装后保持 Everything 运行在后台

### 源码构建

```bash
# 主程序 + helper 子进程（PDF/PPT/.doc/.ppt 提取，基于 Tika）
cargo build --release
cargo build --release -p everydoc_extractous

# 运行
target/release/EveryDoc.exe

# 打包发布
./scripts/build-package.sh [version]
```

说明：
- helper 可执行文件（`everydoc_extractous.exe`）必须与 `EveryDoc.exe` 放在同一目录
- `lang/` 为 UI 语言包（12 种语言），需放在 exe 旁边；放入自定义 `<code>.json` 即可扩展
- Everything64.dll 由构建时从 `resource/` 带入（见 `scripts/build-package.sh`）
- 打完整发布 zip：`bash scripts/build-package.sh [版本]`（若已安装 Tesseract OCR 会一并打包，同时附上 LICENSE 与 THIRD_PARTY_NOTICES.txt）
- **注意**：直接运行 `cargo build` 出来的 exe 在 Windows 下可能与完整包行为有差异（例如打开文件、打开目录异常），建议用 `scripts/build-package.sh` 打完整包后再测试

### 首次使用

1. 启动 EveryDoc，程序会自动：
   - 检测可用盘符（C/D/E/...）
   - 在每个盘符根目录创建 `.everydoc_index/` （每个盘符独立索引，为了移动硬盘不重复建立索引）
   - 使用 Everything 扫描所有文档文件
   - 并行提取文本内容并建立索引

2. **OCR 初始设置**（首次或手动触发）：
   - 点击右上角「⚙️ 设置」→ 「提取器配置」
   - 推荐勾选 PDF 并保存
   - 选择 OCR 语言（简中/繁中/英文等）
   - 点击「保存并重新同步」

3. 初始化完成后，在搜索框输入关键词即可搜索

---

## 📄 开源协议

MIT License

---

## 🙏 致谢

**核心引擎**
- [Everything](https://www.voidtools.com/) - 毫秒级文件索引与扫描，也是本项目的灵感来源
- [Tantivy](https://github.com/quickwit-oss/tantivy) - Rust 全文搜索引擎
- [jieba-rs](https://github.com/messense/jieba-rs) - 中文分词
- [Tesseract](https://tesseract-ocr.github.io/) - OCR 引擎（PDF 文本提取）

**文档解析**
- [calamine](https://github.com/tafia/calamine) - Excel（.xlsx / .xls / .xlsb）单元格提取
- [docx-rs](https://github.com/cstuvart/docx-rs) - Word（.docx）文档解析
- [extractous](https://github.com/yobix-ai/extractous) / [Apache Tika](https://tika.apache.org/) - PDF / PPT 及其他格式（通过内置 helper 子进程）
- [zip](https://github.com/zip-rs/zip2) - ZIP 容器解压（.pptx / .xlsx）
- [quick-xml](https://github.com/tafia/quick-xml) - 高性能 XML 解析
- [csv](https://github.com/BurntSushi/rust-csv) - CSV 文本解析
- [encoding_rs](https://github.com/hsivonen/encoding_rs) - 字符编码转换

**UI 与存储**
- [Slint](https://slint.dev/) - 现代化原生 UI 框架
- [tray-icon](https://github.com/tauri-apps/tray-icon) - 系统托盘图标与菜单
- [rusqlite](https://github.com/rusqlite/rusqlite) - SQLite 索引元数据存储
- [rfd](https://github.com/PolyMeile/rfd) - 原生文件对话框
