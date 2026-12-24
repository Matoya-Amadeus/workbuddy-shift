// T1a · 失败诊断（路径 + 行号 + 列号 + 字节数 + 脱敏摘要）

/// 中间坏行：诊断必须带正文绝对路径、行号、列号、字节数、是否末行，且**不改**
/// `Unavailable` 里的原句（前端提示与排障脚本按那个骨架匹配）。
#[test]
fn diagnostic_points_at_the_damaged_line_with_path_and_size() {
    let dir = TempDir::new("diag");
    let own = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let good = sample_body(own);
    let text = format!("{}hello\n{}\n", good, r#"{"b":2}"#);
    let path = dir.path().join("broken.jsonl");
    std::fs::write(&path, &text).unwrap();

    let (state, diagnostic) = read_content_snapshot_diag(&path, own, ReadPolicy::Strict);
    let ContentState::Unavailable(reason) = &state else {
        panic!("中间坏行必须判为不可验证，实际 {state:?}");
    };
    let diagnostic = diagnostic.expect("坏行必须给出诊断");
    assert_eq!(&diagnostic.reason, reason, "诊断与状态必须同一句原因");
    assert_eq!(diagnostic.path, path, "必须带正文文件的绝对路径");
    assert_eq!(diagnostic.line, 3, "第 3 行是坏行");
    assert_eq!(diagnostic.column, 1, "解析器在第 1 列就失败");
    assert_eq!(diagnostic.bytes, "hello".len());
    assert_eq!(diagnostic.excerpt, "hello");
    assert!(!diagnostic.is_last, "第 3 行不是末行");
    // 旧入口行为逐字不变（同一句原因、同样不给诊断）。
    assert_eq!(read_content_snapshot(&path, own), state);
}

/// 诊断里的行内容必须脱敏：裸 NUL 与制表符都要转义，不能把用户正文原样带进日志。
#[test]
fn diagnostic_excerpt_escapes_control_characters() {
    let dir = TempDir::new("diag-escape");
    let own = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let bad = "\u{0}\u{0}\t秘密";
    let text = format!("{}{bad}\n", sample_body(own));
    // 夹具文件名不能叫 `nul.jsonl`：Windows 上 `nul` 是保留设备名，写不出普通文件。
    let path = dir.path().join("control-chars.jsonl");
    std::fs::write(&path, &text).unwrap();

    let (_, diagnostic) = read_content_snapshot_diag(&path, own, ReadPolicy::Strict);
    let diagnostic = diagnostic.expect("带 NUL 的行必须给出诊断");
    assert_eq!(diagnostic.line, 3);
    assert!(
        !diagnostic.excerpt.chars().any(char::is_control),
        "摘要里不得出现原始控制字符：{:?}",
        diagnostic.excerpt
    );
    assert!(
        diagnostic.excerpt.starts_with("\\u{0}\\u{0}\\t"),
        "{}",
        diagnostic.excerpt
    );
    assert!(
        diagnostic.excerpt.contains("秘密"),
        "可读内容应保留（便于用户认行）"
    );
    // 字节数按字节算：2 个 NUL + 1 个 tab + 「秘密」6 字节。
    assert_eq!(diagnostic.bytes, bad.len());
}

/// 可读正文与「文件不存在」都不产生诊断：诊断只服务「读得出但不合法」这一类。
#[test]
fn diagnostic_is_absent_when_content_is_readable_or_missing() {
    let dir = TempDir::new("diag-ok");
    let own = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let ok = dir.path().join("ok.jsonl");
    std::fs::write(&ok, sample_body(own)).unwrap();
    let (state, diagnostic) = read_content_snapshot_diag(&ok, own, ReadPolicy::Strict);
    assert!(matches!(state, ContentState::Ready(_)));
    assert!(diagnostic.is_none());

    let (state, diagnostic) =
        read_content_snapshot_diag(&dir.path().join("missing.jsonl"), own, ReadPolicy::Strict);
    assert_eq!(state, ContentState::Missing);
    assert!(diagnostic.is_none());
}

/// 摘要上限 80 字符 + 省略号；截图/日志不会因此被撑爆。
#[test]
fn line_excerpt_keeps_first_eighty_chars() {
    let long = "汉".repeat(200);
    let excerpt = line_excerpt(&long);
    assert_eq!(excerpt.chars().filter(|ch| *ch == '汉').count(), 80);
    assert!(excerpt.ends_with('…'));
    assert_eq!(line_excerpt("short"), "short", "短行不加省略号");
}
