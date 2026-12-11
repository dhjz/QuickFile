//! 快速新建文件/文件夹的类型定义、模板生成与最小 OOXML（.docx / .xlsx）构造。

use cpui::IconName;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

/// 快速新建支持的条目类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NewKind {
    Folder,
    Empty,
    Txt,
    Markdown,
    Html,
    Js,
    Css,
    Go,
    Docx,
    Xlsx,
}

impl NewKind {
    /// 下拉菜单分组，组间用分割线隔开。
    pub const MENU_GROUPS: &'static [&'static [NewKind]] = &[
        &[NewKind::Folder, NewKind::Empty],
        &[
            NewKind::Txt,
            NewKind::Markdown,
            NewKind::Html,
            NewKind::Js,
            NewKind::Css,
            NewKind::Go,
        ],
        &[NewKind::Docx, NewKind::Xlsx],
    ];

    /// 下拉菜单显示文本。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Folder => "文件夹",
            Self::Empty => "空白文件",
            Self::Txt => "文本文件 (.txt)",
            Self::Markdown => "Markdown (.md)",
            Self::Html => "HTML (.html)",
            Self::Js => "JavaScript (.js)",
            Self::Css => "CSS (.css)",
            Self::Go => "Go (.go)",
            Self::Docx => "Word 文档 (.docx)",
            Self::Xlsx => "Excel 表格 (.xlsx)",
        }
    }

    /// 命名弹窗标题。
    pub const fn dialog_title(self) -> &'static str {
        match self {
            Self::Folder => "新建文件夹",
            Self::Empty => "新建空白文件",
            Self::Txt => "新建文本文件",
            Self::Markdown => "新建 Markdown",
            Self::Html => "新建 HTML",
            Self::Js => "新建 JavaScript",
            Self::Css => "新建 CSS",
            Self::Go => "新建 Go 文件",
            Self::Docx => "新建 Word 文档",
            Self::Xlsx => "新建 Excel 表格",
        }
    }

    /// 下拉菜单图标。
    pub const fn icon(self) -> IconName {
        match self {
            Self::Folder => IconName::FolderPlus,
            Self::Empty => IconName::File,
            Self::Txt | Self::Markdown | Self::Docx => IconName::FileText,
            Self::Html | Self::Js | Self::Css | Self::Go => IconName::FileCode,
            Self::Xlsx => IconName::Table,
        }
    }

    /// 默认文件名主干（不含扩展名）。
    pub const fn default_stem(self) -> &'static str {
        match self {
            Self::Folder => "新建文件夹",
            Self::Empty => "新建文件",
            Self::Txt => "新建文本",
            Self::Markdown => "README",
            Self::Html => "index",
            Self::Js => "index",
            Self::Css => "style",
            Self::Go => "main",
            Self::Docx => "新建文档",
            Self::Xlsx => "新建表格",
        }
    }

    /// 默认扩展名（不含点号；文件夹与空白文件为空）。
    pub const fn ext(self) -> &'static str {
        match self {
            Self::Folder | Self::Empty => "",
            Self::Txt => "txt",
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Js => "js",
            Self::Css => "css",
            Self::Go => "go",
            Self::Docx => "docx",
            Self::Xlsx => "xlsx",
        }
    }
}

/// 生成当前目录下不冲突的默认名称（输入区不带后缀名，如 `index.html` 已存在则返回 `index (2)`）。
pub fn default_name(dir: &Path, kind: NewKind) -> String {
    let stem = kind.default_stem();
    let ext = kind.ext();
    let make_stem = |suffix: Option<usize>| -> String {
        match suffix {
            None => stem.to_string(),
            Some(n) => format!("{stem} ({n})"),
        }
    };
    let with_ext = |base: &str| -> String {
        if ext.is_empty() {
            base.to_string()
        } else {
            format!("{base}.{ext}")
        }
    };

    let first = make_stem(None);
    if !dir.join(with_ext(&first)).exists() {
        return first;
    }
    for n in 2..=999 {
        let cand = make_stem(Some(n));
        if !dir.join(with_ext(&cand)).exists() {
            return cand;
        }
    }
    first
}

/// 校验用户输入的名称；指定类型会自动附带对应扩展名（自定义扩展名请使用「空白文件」）。
pub fn resolve_name(input: &str, kind: NewKind) -> Result<String, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("名称不能为空");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("名称不能为 . 或 ..");
    }
    const INVALID_CHARS: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];
    if trimmed.chars().any(|c| INVALID_CHARS.contains(&c) || c.is_control()) {
        return Err("名称包含非法字符");
    }

    let ext = kind.ext();
    if ext.is_empty() {
        Ok(trimmed.to_string())
    } else if trimmed.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
        Ok(trimmed.to_string())
    } else {
        Ok(format!("{trimmed}.{ext}"))
    }
}

/// 在 `dir` 下创建指定类型的文件或文件夹。
pub fn create_item(dir: &Path, final_name: &str, kind: NewKind) -> Result<(), String> {
    let target = dir.join(final_name);
    if target.exists() {
        return Err(format!("已存在：{final_name}"));
    }

    if kind == NewKind::Folder {
        return fs::create_dir(&target).map_err(|e| format!("创建文件夹失败：{e}"));
    }

    let bytes = template_bytes(kind);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| format!("创建文件失败：{e}"))?;
    file.write_all(&bytes)
        .map_err(|e| format!("写入模板失败：{e}"))
}

fn template_bytes(kind: NewKind) -> Vec<u8> {
    match kind {
        NewKind::Folder
        | NewKind::Empty
        | NewKind::Txt
        | NewKind::Markdown
        | NewKind::Js => Vec::new(),
        NewKind::Html => concat!(
            "<!DOCTYPE html>\n",
            "<html lang=\"zh-CN\">\n",
            "<head>\n",
            "    <meta charset=\"UTF-8\">\n",
            "    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n",
            "    <title>文档</title>\n",
            "</head>\n",
            "<body>\n",
            "    \n",
            "</body>\n",
            "</html>\n",
        )
        .as_bytes()
        .to_vec(),
        NewKind::Css => concat!(
            "* {\n",
            "    box-sizing: border-box;\n",
            "    margin: 0;\n",
            "    padding: 0;\n",
            "}\n",
        )
        .as_bytes()
        .to_vec(),
        NewKind::Go => concat!(
            "package main\n\n",
            "import \"fmt\"\n\n",
            "func main() {\n",
            "\tfmt.Println(\"Hello, World!\")\n",
            "}\n",
        )
        .as_bytes()
        .to_vec(),
        NewKind::Docx => build_minimal_docx(),
        NewKind::Xlsx => build_minimal_xlsx(),
    }
}

fn build_minimal_docx() -> Vec<u8> {
    const CONTENT_TYPES: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#;

    const RELS: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    const DOCUMENT: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p/>
    <w:sectPr/>
  </w:body>
</w:document>"#;

    build_store_zip(&[
        ("[Content_Types].xml", CONTENT_TYPES),
        ("_rels/.rels", RELS),
        ("word/document.xml", DOCUMENT),
    ])
}

fn build_minimal_xlsx() -> Vec<u8> {
    const CONTENT_TYPES: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#;

    const RELS: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

    const WORKBOOK_RELS: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

    const WORKBOOK: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="Sheet1" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>"#;

    const SHEET1: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <sheetData/>
</worksheet>"#;

    build_store_zip(&[
        ("[Content_Types].xml", CONTENT_TYPES),
        ("_rels/.rels", RELS),
        ("xl/_rels/workbook.xml.rels", WORKBOOK_RELS),
        ("xl/workbook.xml", WORKBOOK),
        ("xl/worksheets/sheet1.xml", SHEET1),
    ])
}

/// 纯 Rust 构造无压缩（STORE）ZIP 字节流，避免引入额外压缩 crate 依赖。
fn build_store_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for &(name, data) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = data.len() as u32;
        let name_len = name_bytes.len() as u16;
        let local_offset = out.len() as u32;

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes());  // flags
        out.extend_from_slice(&0u16.to_le_bytes());  // compression = STORE
        out.extend_from_slice(&0u16.to_le_bytes());  // mod time
        out.extend_from_slice(&0u16.to_le_bytes());  // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());  // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central directory file header
        central_dir.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // flags
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // compression = STORE
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // mod date
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&size.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // disk number
        central_dir.extend_from_slice(&0u16.to_le_bytes());  // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes());  // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = central_dir.len() as u32;
    let count = entries.len() as u16;
    out.extend_from_slice(&central_dir);

    // End of central directory record
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_name_appends_ext_and_validates() {
        assert_eq!(resolve_name("about", NewKind::Html).unwrap(), "about.html");
        assert_eq!(resolve_name("v1.0", NewKind::Js).unwrap(), "v1.0.js");
        assert_eq!(resolve_name("index.js", NewKind::Js).unwrap(), "index.js");
        assert_eq!(resolve_name("custom.yaml", NewKind::Empty).unwrap(), "custom.yaml");
        assert_eq!(resolve_name("src", NewKind::Folder).unwrap(), "src");
        assert!(resolve_name("   ", NewKind::Txt).is_err());
        assert!(resolve_name("a/b", NewKind::Txt).is_err());
        assert!(resolve_name("a:b", NewKind::Txt).is_err());
    }

    #[test]
    fn minimal_ooxml_zip_has_valid_headers() {
        let docx = build_minimal_docx();
        assert_eq!(&docx[..4], b"PK\x03\x04");
        assert!(docx.windows(4).any(|w| w == b"PK\x01\x02"));
        assert!(docx.windows(4).any(|w| w == b"PK\x05\x06"));

        let xlsx = build_minimal_xlsx();
        assert_eq!(&xlsx[..4], b"PK\x03\x04");
        assert!(xlsx.windows(4).any(|w| w == b"PK\x01\x02"));
        assert!(xlsx.windows(4).any(|w| w == b"PK\x05\x06"));
    }

    #[test]
    fn create_and_conflict_avoidance() {
        let tmp = std::env::temp_dir().join(format!("qf_create_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let n1 = default_name(&tmp, NewKind::Html);
        assert_eq!(n1, "index");
        let f1 = resolve_name(&n1, NewKind::Html).unwrap();
        assert_eq!(f1, "index.html");
        create_item(&tmp, &f1, NewKind::Html).unwrap();
        let html = fs::read_to_string(tmp.join("index.html")).unwrap();
        assert!(html.contains("lang=\"zh-CN\""));

        let n2 = default_name(&tmp, NewKind::Html);
        assert_eq!(n2, "index (2)");

        assert_eq!(default_name(&tmp, NewKind::Js), "index");
        create_item(&tmp, "index.js", NewKind::Js).unwrap();
        assert_eq!(fs::read_to_string(tmp.join("index.js")).unwrap(), "");

        create_item(&tmp, "README.md", NewKind::Markdown).unwrap();
        assert_eq!(fs::read_to_string(tmp.join("README.md")).unwrap(), "");

        create_item(&tmp, "docs", NewKind::Folder).unwrap();
        assert!(tmp.join("docs").is_dir());

        let _ = fs::remove_dir_all(&tmp);
    }
}
