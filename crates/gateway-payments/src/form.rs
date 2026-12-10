//! `application/x-www-form-urlencoded` bodies with the contract's bracket notation for
//! nested fields (`line_items[0][price]=…`, `metadata[plan]=…`).

pub(crate) fn encode(fields: &[(String, String)]) -> String {
    let mut s = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in fields {
        s.append_pair(k, v);
    }
    s.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brackets_and_unicode_are_percent_encoded() {
        let body = encode(&[("metadata[plan]".into(), "cloud_pass_1m".into()), ("metadata[name]".into(), "پشمک & co".into())]);
        assert_eq!(body, "metadata%5Bplan%5D=cloud_pass_1m&metadata%5Bname%5D=%D9%BE%D8%B4%D9%85%DA%A9+%26+co");
    }
}
