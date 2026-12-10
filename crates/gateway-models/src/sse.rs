//! Server-sent events, decoded incrementally from arbitrary byte chunks.
//!
//! Network chunks split anywhere: inside a line, inside a multi-byte UTF-8 character, between
//! `\r` and `\n`. The decoder buffers bytes, splits only on complete lines, and decodes each
//! line as UTF-8 then. Comment lines (`: …`) are the gateway's keep-alives and are reported
//! separately so the caller can reset its idle timer without treating them as data.

/// One decoded unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// The `data:` payload of one event (several `data:` lines joined with `\n`).
    Data(String),
    /// A comment line, such as `: OPENROUTER PROCESSING`.
    Comment,
    /// The `[DONE]` sentinel that ends a Chat Completions stream.
    Done,
}

#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
    data: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the event stream is not valid UTF-8")]
pub struct InvalidUtf8;

impl Decoder {
    /// Feeds one network chunk and returns the frames it completed.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<Frame>, InvalidUtf8> {
        self.pending.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some(pos) = self.pending.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8(line).map_err(|_| InvalidUtf8)?;
            self.line(&line, &mut frames);
        }
        Ok(frames)
    }

    /// The stream ended: an event without its closing blank line is still delivered.
    pub fn finish(&mut self) -> Result<Vec<Frame>, InvalidUtf8> {
        let mut frames = Vec::new();
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            let line = String::from_utf8(rest).map_err(|_| InvalidUtf8)?;
            self.line(line.trim_end_matches('\r'), &mut frames);
        }
        self.dispatch(&mut frames);
        Ok(frames)
    }

    fn line(&mut self, line: &str, frames: &mut Vec<Frame>) {
        if line.is_empty() {
            self.dispatch(frames);
        } else if line.starts_with(':') {
            frames.push(Frame::Comment);
        } else {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            // `event:`, `id:` and `retry:` carry nothing this contract uses.
            if field == "data" {
                match &mut self.data {
                    Some(data) => {
                        data.push('\n');
                        data.push_str(value);
                    }
                    None => self.data = Some(value.to_owned()),
                }
            }
        }
    }

    fn dispatch(&mut self, frames: &mut Vec<Frame>) {
        if let Some(data) = self.data.take() {
            frames.push(if data.trim() == "[DONE]" { Frame::Done } else { Frame::Data(data) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_all(chunks: &[&[u8]]) -> Vec<Frame> {
        let mut d = Decoder::default();
        let mut out = Vec::new();
        for c in chunks {
            out.extend(d.feed(c).unwrap());
        }
        out.extend(d.finish().unwrap());
        out
    }

    #[test]
    fn whole_events_comments_and_done() {
        let frames = decode_all(&[b": OPENROUTER PROCESSING\n\ndata: {\"a\":1}\n\ndata: [DONE]\n\n"]);
        assert_eq!(frames, vec![Frame::Comment, Frame::Data("{\"a\":1}".into()), Frame::Done]);
    }

    #[test]
    fn splits_anywhere_including_inside_a_multibyte_character_and_crlf() {
        let text = "data: {\"c\":\"سلام\"}\r\n\r\ndata: [DONE]\r\n\r\n".as_bytes();
        // Split at every byte boundary: the result must not depend on where the network cut.
        for cut in 1..text.len() {
            let frames = decode_all(&[&text[..cut], &text[cut..]]);
            assert_eq!(frames, vec![Frame::Data("{\"c\":\"سلام\"}".into()), Frame::Done], "cut at {cut}");
        }
    }

    #[test]
    fn multi_line_data_and_ignored_fields() {
        let frames = decode_all(&[b"event: message\nid: 7\ndata: line one\ndata: line two\n\n"]);
        assert_eq!(frames, vec![Frame::Data("line one\nline two".into())]);
    }

    #[test]
    fn an_unterminated_last_event_is_still_delivered() {
        assert_eq!(decode_all(&[b"data: {\"x\":2}"]), vec![Frame::Data("{\"x\":2}".into())]);
    }

    #[test]
    fn invalid_utf8_is_an_error_not_garbage() {
        let mut d = Decoder::default();
        assert_eq!(d.feed(b"data: \xff\xfe\n"), Err(InvalidUtf8));
    }
}
