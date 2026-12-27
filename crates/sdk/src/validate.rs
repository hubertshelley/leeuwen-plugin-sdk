use crate::manifest::{Delivery, PackageManifest, ParamKind, ParamSpec};
use crate::protocol::{ArtifactKind, ArtifactRef, ErrorCode, ProtocolError};
use crate::{MANIFEST_SCHEMA_VERSION, MAX_FRAME_PIXELS, PROTOCOL_MAJOR};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path, PathBuf};

/// Parses the major segment of a semantic version string (e.g. `"1.0.0"` -> `Some(1)`).
pub fn protocol_major_of(version: &str) -> Option<u16> {
    version.split('.').next()?.parse::<u16>().ok()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && !id.starts_with('-')
        && id.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// Validates a relative path declared inside a package manifest or task directory
/// without touching the filesystem.
pub fn validate_package_relative_path(raw: &str) -> Result<PathBuf, ProtocolError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            "路径为空或包含非法 NUL 字节",
        ));
    }
    if raw.contains('\\') {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            "路径禁止包含反斜杠分隔符",
        ));
    }
    // Reject Windows drive prefixes (e.g. `C:foo` or `C:/foo`) on all platforms.
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            "禁止绝对盘符路径",
        ));
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            "禁止绝对路径",
        ));
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ProtocolError::new(
                    ErrorCode::SecurityViolation,
                    format!("路径越界：{raw}"),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            "路径必须指向具体文件",
        ));
    }
    Ok(clean)
}

/// Resolves a relative artifact path strictly inside `task_dir`, rejecting `..`,
/// absolute paths, drive prefixes, and symlink escapes.
pub fn resolve_scoped_path(task_dir: &Path, rel_path: &str) -> Result<PathBuf, ProtocolError> {
    let rel = validate_package_relative_path(rel_path)?;
    let canon_root = std::fs::canonicalize(task_dir).map_err(|e| {
        ProtocolError::new(ErrorCode::InvalidInput, format!("任务目录不可访问：{e}"))
    })?;
    let joined = canon_root.join(&rel);
    if joined.exists() {
        let canon = std::fs::canonicalize(&joined).map_err(|e| {
            ProtocolError::new(
                ErrorCode::SecurityViolation,
                format!("制品路径不可解析：{e}"),
            )
        })?;
        if !canon.starts_with(&canon_root) {
            return Err(ProtocolError::new(
                ErrorCode::SecurityViolation,
                format!("制品路径通过符号链接逃逸任务目录：{rel_path}"),
            ));
        }
        return Ok(canon);
    }
    // For non-existent output paths, canonicalize the deepest existing ancestor to block symlinked parents.
    let mut probe = joined.as_path();
    let mut tail = Vec::new();
    while !probe.exists() {
        let Some(name) = probe.file_name() else {
            return Err(ProtocolError::new(
                ErrorCode::SecurityViolation,
                format!("无效输出路径：{rel_path}"),
            ));
        };
        tail.push(name);
        probe = probe
            .parent()
            .ok_or_else(|| ProtocolError::new(ErrorCode::SecurityViolation, "无法确定输出目录"))?;
    }
    let mut resolved = std::fs::canonicalize(probe).map_err(|e| {
        ProtocolError::new(ErrorCode::SecurityViolation, format!("父目录不可解析：{e}"))
    })?;
    if !resolved.starts_with(&canon_root) {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            format!("输出路径父目录逃逸任务目录：{rel_path}"),
        ));
    }
    for name in tail.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Validates a `PackageManifest` structure, version compatibility, IDs, paths, and parameter defaults.
pub fn validate_manifest(m: &PackageManifest) -> Result<(), ProtocolError> {
    if m.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(ProtocolError::new(
            ErrorCode::Unsupported,
            format!("不支持的清单 schema_version：{}", m.schema_version),
        ));
    }
    if m.protocol_major != PROTOCOL_MAJOR {
        return Err(ProtocolError::new(
            ErrorCode::Unsupported,
            format!(
                "协议主版本不兼容：期望 {PROTOCOL_MAJOR}，实际 {}",
                m.protocol_major
            ),
        ));
    }
    if !valid_id(&m.id) {
        return Err(ProtocolError::new(
            ErrorCode::InvalidInput,
            format!("无效的插件包 ID：{}", m.id),
        ));
    }
    if m.name.trim().is_empty() || semver::Version::parse(&m.version).is_err() {
        return Err(ProtocolError::new(
            ErrorCode::InvalidInput,
            "插件名称不能为空，版本必须符合 SemVer",
        ));
    }
    if m.has_manager && m.delivery == Delivery::ResourcePack {
        return Err(ProtocolError::new(
            ErrorCode::InvalidInput,
            "资源包不能声明管理器",
        ));
    }
    if m.delivery == Delivery::ResourcePack {
        if m.resources.is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                "资源包至少需要声明一项 resource",
            ));
        }
    } else {
        let entry = m.entrypoint.as_deref().ok_or_else(|| {
            ProtocolError::new(ErrorCode::InvalidInput, "可执行插件必须声明 entrypoint")
        })?;
        validate_package_relative_path(entry)?;
    }
    for ext in &m.supported_extensions {
        if ext.is_empty()
            || ext.starts_with('.')
            || !ext
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                format!("无效的文件扩展名声明：{ext}"),
            ));
        }
    }
    let mut res_ids = HashSet::new();
    for res in &m.resources {
        if !valid_id(&res.id) || !res_ids.insert(res.id.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                format!("重复或无效的资源 ID：{}", res.id),
            ));
        }
        validate_package_relative_path(&res.path)?;
    }
    let mut cmd_ids = HashSet::new();
    for cmd in &m.commands {
        if !valid_id(&cmd.id) || !cmd_ids.insert(cmd.id.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                format!("重复或无效的命令 ID：{}", cmd.id),
            ));
        }
        if cmd.title.trim().is_empty() || cmd.group.trim().is_empty() {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                format!("命令 {} 缺少 title 或 group", cmd.id),
            ));
        }
        let mut param_keys = HashSet::new();
        for param in &cmd.params {
            if param.key.trim().is_empty() || !param_keys.insert(param.key.as_str()) {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidInput,
                    format!("命令 {} 含重复或空参数键：{}", cmd.id, param.key),
                ));
            }
            if !param.kind.is_valid() {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidInput,
                    format!("命令 {} 参数 {} 描述或默认值非法", cmd.id, param.key),
                ));
            }
        }
    }
    let mut seen = HashSet::new();
    for hint in &m.contributes {
        let invalid = !cmd_ids.contains(hint.command.as_str())
            || !seen.insert(&hint.command)
            || hint.title.chars().count() > 64
            || hint.title.chars().any(char::is_control)
            || hint.locations.len() > 16
            || hint.keywords.len() > 32
            || hint.option_labels.len() > 32
            || hint.option_labels.iter().any(|(key, labels)| {
                let Some(ParamKind::Enum { options, .. }) = m
                    .commands
                    .iter()
                    .find(|cmd| cmd.id == hint.command)
                    .and_then(|cmd| cmd.params.iter().find(|p| p.key == *key))
                    .map(|p| &p.kind)
                else {
                    return true;
                };
                labels.len() > 128
                    || labels.iter().any(|(value, label)| {
                        !options.contains(value)
                            || label.trim().is_empty()
                            || label.chars().count() > 32
                            || label.chars().any(char::is_control)
                    })
            })
            || hint.locations.iter().any(|s| s.len() > 64 || !valid_id(s))
            || hint
                .keywords
                .iter()
                .any(|s| s.len() > 128 || s.chars().any(char::is_control));
        if invalid {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                "无效或重复的命令贡献",
            ));
        }
    }
    Ok(())
}

/// Validates and fills default values for user-supplied parameters against `specs`.
pub fn validate_params(
    specs: &[ParamSpec],
    provided: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, ProtocolError> {
    let mut out = BTreeMap::new();
    let known: HashSet<&str> = specs.iter().map(|s| s.key.as_str()).collect();
    for key in provided.keys() {
        if !known.contains(key.as_str()) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                format!("未知参数：{key}"),
            ));
        }
    }
    for spec in specs {
        let val = provided
            .get(&spec.key)
            .cloned()
            .unwrap_or_else(|| spec.kind.default_value());
        match &spec.kind {
            ParamKind::Number { min, max, .. } => {
                let n = val.as_f64().ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 需要数值", spec.key),
                    )
                })?;
                if !n.is_finite() || !(*min..=*max).contains(&n) {
                    return Err(ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 超出范围 [{min}, {max}]", spec.key),
                    ));
                }
            }
            ParamKind::Bool { .. } => {
                if !val.is_boolean() {
                    return Err(ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 需要布尔值", spec.key),
                    ));
                }
            }
            ParamKind::Enum { options, .. } => {
                let s = val.as_str().ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 需要枚举字符串", spec.key),
                    )
                })?;
                if !options.iter().any(|o| o == s) {
                    return Err(ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 取值无效：{s}", spec.key),
                    ));
                }
            }
            ParamKind::String { max_len, .. } => {
                let s = val.as_str().ok_or_else(|| {
                    ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 需要字符串", spec.key),
                    )
                })?;
                if max_len.is_some_and(|limit| s.chars().count() > limit) {
                    return Err(ProtocolError::new(
                        ErrorCode::InvalidInput,
                        format!("参数 {} 超过最大长度", spec.key),
                    ));
                }
            }
        }
        out.insert(spec.key.clone(), val);
    }
    Ok(out)
}

/// Validates a half-open `[x0, y0, x1, y1]` ROI rectangle against full frame dimensions.
pub fn validate_roi(roi: [u32; 4], width: u32, height: u32) -> Result<(), ProtocolError> {
    let [x0, y0, x1, y1] = roi;
    if x0 >= x1 || y0 >= y1 || x1 > width || y1 > height {
        return Err(ProtocolError::new(
            ErrorCode::InvalidInput,
            format!("选区 [{x0},{y0},{x1},{y1}] 为空或越界（图像 {width}×{height}）"),
        ));
    }
    Ok(())
}

/// Validates an artifact reference on disk (path containment, budget, byte length, frame dims, SHA-256).
pub fn validate_artifact(
    task_dir: &Path,
    artifact: &ArtifactRef,
    max_bytes: u64,
) -> Result<PathBuf, ProtocolError> {
    let resolved = resolve_scoped_path(task_dir, &artifact.path)?;
    let meta = std::fs::metadata(&resolved).map_err(|e| {
        ProtocolError::new(ErrorCode::InvalidInput, format!("无法读取制品元数据：{e}"))
    })?;
    if !meta.is_file() {
        return Err(ProtocolError::new(
            ErrorCode::SecurityViolation,
            "制品必须是普通文件",
        ));
    }
    let actual_len = meta.len();
    if actual_len != artifact.byte_len {
        return Err(ProtocolError::new(
            ErrorCode::InvalidInput,
            format!(
                "制品字节数不符：声明 {}，实际 {actual_len}",
                artifact.byte_len
            ),
        ));
    }
    if max_bytes > 0 && actual_len > max_bytes {
        return Err(ProtocolError::new(
            ErrorCode::BudgetExceeded,
            format!("制品大小 {actual_len} 字节超出预算 {max_bytes}"),
        ));
    }
    if let Some(frame) = &artifact.frame {
        let pixels = u64::from(frame.width)
            .checked_mul(u64::from(frame.height))
            .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidInput, "图像尺寸溢出"))?;
        if !(1..=MAX_FRAME_PIXELS).contains(&pixels) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidInput,
                format!("图像尺寸无效：{}×{}", frame.width, frame.height),
            ));
        }
        if artifact.kind == ArtifactKind::RawFrame {
            let expected = frame
                .format
                .expected_byte_len(frame.width, frame.height)
                .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidInput, "像素字节数溢出"))?;
            if actual_len != expected {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidInput,
                    format!("raw_frame 字节数不符：期望 {expected}，实际 {actual_len}"),
                ));
            }
        }
    }
    if let Some(expected_hash) = artifact.sha256.as_deref() {
        let bytes = std::fs::read(&resolved).map_err(|e| {
            ProtocolError::new(ErrorCode::Failed, format!("读取制品校验摘要失败：{e}"))
        })?;
        let actual_hash = sha256_hex(&bytes);
        if !actual_hash.eq_ignore_ascii_case(expected_hash) {
            return Err(ProtocolError::new(
                ErrorCode::SecurityViolation,
                format!("制品 SHA-256 校验失败：{expected_hash} != {actual_hash}"),
            ));
        }
    }
    Ok(resolved)
}

/// Compact FIPS 180-4 SHA-256 hex digest (pure `std`, zero external crypto crates).
pub fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(out, "{word:08x}");
    }
    out
}
