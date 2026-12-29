//! 最小 protobuf 线格式解码（无 schema）。
//!
//! Cursor 新版 Agent 会话（IDE 守护进程 / CLI·ACP）把每条消息存成按内容寻址的
//! protobuf blob，官方没有公开 schema。这里只做线格式拆解，字段号的语义在
//! [`super::agent`] 里按实测约定解释。任何结构性损坏（截断、非法线类型）都让
//! 整个 buffer 判为「不是 message」，由调用方跳过该 blob。

/// 一个字段的值，按线格式的三种载荷类型区分（fixed32/64 单列以便无损往返）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldValue<'a> {
    Varint(u64),
    Fixed64(u64),
    Bytes(&'a [u8]),
    Fixed32(u32),
}

/// 解析后的 message：按出现顺序保留全部字段（含重复字段号）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message<'a> {
    fields: Vec<(u32, FieldValue<'a>)>,
}

impl<'a> Message<'a> {
    /// 线格式拆解；buffer 不是合法 message 时返回 None。
    pub(crate) fn parse(buf: &'a [u8]) -> Option<Self> {
        if buf.is_empty() {
            return None;
        }
        let mut fields = Vec::new();
        let mut rest = buf;
        while !rest.is_empty() {
            let (tag, after_tag) = read_varint(rest)?;
            let (field, wire) = (
                u32::try_from(tag >> 3).ok().filter(|f| *f > 0)?,
                (tag & 7) as u8,
            );
            let (value, after) = match wire {
                0 => {
                    let (v, after) = read_varint(after_tag)?;
                    (FieldValue::Varint(v), after)
                }
                1 => {
                    let (bytes, after) = after_tag.split_first_chunk::<8>()?;
                    (FieldValue::Fixed64(u64::from_le_bytes(*bytes)), after)
                }
                2 => {
                    let (len, after_len) = read_varint(after_tag)?;
                    let len = usize::try_from(len).ok()?;
                    let (bytes, after) = after_len.split_at_checked(len)?;
                    (FieldValue::Bytes(bytes), after)
                }
                5 => {
                    let (bytes, after) = after_tag.split_first_chunk::<4>()?;
                    (FieldValue::Fixed32(u32::from_le_bytes(*bytes)), after)
                }
                _ => return None,
            };
            fields.push((field, value));
            rest = after;
        }
        Some(Self { fields })
    }

    /// 全部字段，按出现顺序。
    pub(crate) fn fields(&self) -> &[(u32, FieldValue<'a>)] {
        &self.fields
    }

    /// 指定字段的首个值。
    pub(crate) fn first(&self, field: u32) -> Option<FieldValue<'a>> {
        self.fields
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, v)| *v)
    }

    /// 指定字段是否出现（不看取值）。
    pub(crate) fn has(&self, field: u32) -> bool {
        self.fields.iter().any(|(f, _)| *f == field)
    }

    /// 指定字段的首个 varint。
    pub(crate) fn varint(&self, field: u32) -> Option<u64> {
        match self.first(field)? {
            FieldValue::Varint(v) => Some(v),
            _ => None,
        }
    }

    /// 指定字段的首个长度分隔值。
    pub(crate) fn bytes(&self, field: u32) -> Option<&'a [u8]> {
        match self.first(field)? {
            FieldValue::Bytes(b) => Some(b),
            _ => None,
        }
    }

    /// 指定字段的首个 UTF-8 文本。
    pub(crate) fn text(&self, field: u32) -> Option<&'a str> {
        std::str::from_utf8(self.bytes(field)?).ok()
    }

    /// 指定字段的首个嵌套 message。
    pub(crate) fn nested(&self, field: u32) -> Option<Message<'a>> {
        Message::parse(self.bytes(field)?)
    }
}

/// 是否 32 字节的 blob 引用（sha256）。恰好 32 字节的合法 UTF-8 文本按正文处理：
/// 随机哈希整体落在 UTF-8 合法空间的概率可以忽略。
pub(crate) fn is_ref(bytes: &[u8]) -> bool {
    bytes.len() == 32 && std::str::from_utf8(bytes).is_err()
}

fn read_varint(buf: &[u8]) -> Option<(u64, &[u8])> {
    let mut value = 0u64;
    for (i, &b) in buf.iter().take(10).enumerate() {
        let bits = u64::from(b & 0x7F);
        if i == 9 && bits > 1 {
            return None; // 超过 64 位
        }
        value |= bits << (7 * i);
        if b & 0x80 == 0 {
            return Some((value, &buf[i + 1..]));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用编码：`field << 3 | wire`。
    fn tag(field: u32, wire: u8) -> Vec<u8> {
        varint(u64::from(field) << 3 | u64::from(wire))
    }

    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                return out;
            }
        }
    }

    fn v_field(field: u32, value: u64) -> Vec<u8> {
        let mut out = tag(field, 0);
        out.extend(varint(value));
        out
    }

    fn b_field(field: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = tag(field, 2);
        out.extend(varint(payload.len() as u64));
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn decodes_varints_and_length_delimited_fields() {
        let mut buf = v_field(1, 300);
        buf.extend(b_field(2, b"hi"));
        buf.extend(b_field(2, b""));
        let m = Message::parse(&buf).expect("unexpected None");
        assert_eq!(m.varint(1), Some(300), "多字节 varint");
        assert_eq!(m.varint(2), None, "长度分隔字段不当 varint 取");
        assert_eq!(m.varint(3), None);
        assert_eq!(m.bytes(2), Some(&b"hi"[..]), "同名字段取首个");
        assert_eq!(m.fields().len(), 3, "保留全部重复字段供调用方遍历");
        assert!(m.has(2) && !m.has(9));
    }

    #[test]
    fn decodes_large_varints_without_overflow() {
        let buf = v_field(1, u64::MAX);
        let m = Message::parse(&buf).expect("unexpected None");
        assert_eq!(m.varint(1), Some(u64::MAX));
    }

    #[test]
    fn decodes_fixed32_fixed64_and_nested_messages() {
        let mut buf = tag(7, 1);
        buf.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        buf.extend(tag(8, 5));
        buf.extend_from_slice(&0x0A0B_0C0Du32.to_le_bytes());
        assert_eq!(
            Message::parse(&buf).and_then(|m| m.first(7)),
            Some(FieldValue::Fixed64(0x0102_0304_0506_0708))
        );
        assert_eq!(
            Message::parse(&buf).and_then(|m| m.first(8)),
            Some(FieldValue::Fixed32(0x0A0B_0C0D))
        );

        let mut inner = v_field(1, 5);
        inner.extend(b_field(2, "文字".as_bytes()));
        let buf = b_field(3, &inner);
        let outer = Message::parse(&buf).expect("unexpected None");
        let nested = outer.nested(3).expect("unexpected None");
        assert_eq!(nested.varint(1), Some(5));
        assert_eq!(nested.text(2), Some("文字"));
        assert!(outer.nested(9).is_none());
    }

    #[test]
    fn rejects_structurally_invalid_buffers() {
        assert!(Message::parse(&[]).is_none(), "空 buffer 不是 message");
        assert!(Message::parse(&[0xFF; 11]).is_none(), "varint 超过 64 位");
        assert!(Message::parse(&[0x00]).is_none(), "字段号 0 非法");
        assert!(Message::parse(&[0x0F, 0x01]).is_none(), "线类型 7 不存在");
        assert!(
            Message::parse(&[0x0B, 0x01]).is_none(),
            "group 线类型不支持"
        );
        assert!(
            Message::parse(&[0x12, 0x05, b'a']).is_none(),
            "长度超出 buffer"
        );
        assert!(Message::parse(&[0x09, 0x01]).is_none(), "fixed64 被截断");
        assert!(Message::parse(&[0x0D, 0x01]).is_none(), "fixed32 被截断");
        // 文本不是 protobuf：`{` 的 tag = 字段 12 / 线类型 7
        assert!(Message::parse(br#"{"role":"user"}"#).is_none());
        // 线格式合法但不是预期结构的 buffer 由调用方按「缺字段」处理
        assert!(Message::parse(&[0x08, 0x01]).is_some());
    }

    #[test]
    fn text_requires_valid_utf8_while_hashes_are_not_text() {
        let text = "Summarize for the user. 22 left.";
        assert_eq!(text.len(), 32, "恰好 32 字节的正文不能被当成引用");
        assert!(!is_ref(text.as_bytes()));
        assert!(is_ref(&[0xAB; 32]));
        assert!(!is_ref(&[0xAB; 31]), "引用固定 32 字节");
        let buf = b_field(1, &[0xAB; 32]);
        let m = Message::parse(&buf).expect("unexpected None");
        assert_eq!(m.text(1), None, "非 UTF-8 的 bytes 不是文本");
        assert_eq!(m.bytes(1).map(<[u8]>::len), Some(32));
    }
}
