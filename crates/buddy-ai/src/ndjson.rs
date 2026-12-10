//! Newline-delimited JSON, decoded from arbitrary byte chunks (the local runtime's stream
//! format). Lines are split on complete `\n` only, so a chunk boundary inside a line or a
//! multi-byte character is harmless.

#[derive(Default)]
pub struct Decoder {
    pending: Vec<u8>,
}

impl Decoder {
    /// Returns the complete, non-blank lines this chunk finished, as text.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<Vec<String>, std::string::FromUtf8Error> {
        self.pending.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(pos) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            let text = String::from_utf8(line)?;
            let text = text.trim();
            if !text.is_empty() {
                lines.push(text.to_owned());
            }
        }
        Ok(lines)
    }

    /// The stream ended: a last line without its newline still counts.
    pub fn finish(&mut self) -> Result<Option<String>, std::string::FromUtf8Error> {
        let rest = String::from_utf8(std::mem::take(&mut self.pending))?;
        let rest = rest.trim();
        Ok((!rest.is_empty()).then(|| rest.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_any_split() {
        let text = "{\"a\":\"گربه\"}\n\n{\"b\":2}\r\n{\"c\":3}".as_bytes();
        for cut in 1..text.len() {
            let mut d = Decoder::default();
            let mut lines = d.feed(&text[..cut]).unwrap();
            lines.extend(d.feed(&text[cut..]).unwrap());
            lines.extend(d.finish().unwrap());
            assert_eq!(lines, vec!["{\"a\":\"گربه\"}", "{\"b\":2}", "{\"c\":3}"], "cut at {cut}");
        }
    }
}
