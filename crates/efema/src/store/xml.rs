//! The little XML a store's answers carry: from S3 the keys of a listing,
//! whether it goes on, and the code and message of a refusal; from a WebDAV
//! share the addresses in a listing.
//!
//! Text between a tag's opening and closing, unescaped - not a general XML
//! reader. S3 answers in a fixed shape, without attributes on these tags,
//! without CDATA and without nesting a tag inside one of the same name, and
//! the keys efema writes are plain ASCII; anything that does not read this
//! way is not an answer of S3's. A WebDAV server names its elements with a
//! namespace prefix of its choosing - `D:href`, `d:href`, or none - which
//! [`local`] looks past.

/// The text of every `<tag>…</tag>` in `xml`, in order, unescaped; `None`
/// when one of them does not unescape.
pub(crate) fn all(xml: &str, tag: &str) -> Option<Vec<String>> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let end = after.find(&close)?;
        found.push(unescape(&after[..end])?);
        rest = &after[end + close.len()..];
    }
    Some(found)
}

/// The text of the first `<tag>…</tag>` in `xml`, unescaped.
pub(crate) fn first(xml: &str, tag: &str) -> Option<String> {
    all(xml, tag)?.into_iter().next()
}

/// The text of every element whose name, past any namespace prefix, is
/// `name` - `<href>`, `<D:href>`, `<d:href xmlns:d="DAV:">` - in order,
/// unescaped; `None` when one of them is not closed or does not unescape.
pub(crate) fn local(xml: &str, name: &str) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let tag = &rest[start + 1..];
        let end = tag.find('>')?;
        let inside = &tag[..end];
        rest = &tag[end + 1..];
        if inside.starts_with(['/', '?', '!']) || inside.ends_with('/') {
            continue;
        }
        let qualified = inside.split(|c: char| c.is_ascii_whitespace()).next().unwrap_or_default();
        if qualified.rsplit(':').next() != Some(name) {
            continue;
        }
        let close = format!("</{qualified}>");
        let text = rest.find(&close)?;
        found.push(unescape(&rest[..text])?);
        rest = &rest[text + close.len()..];
    }
    Some(found)
}

/// The five entities XML predefines, and characters by number.
fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let entity = &rest[at + 1..];
        let end = entity.find(';')?;
        let name = &entity[..end];
        let character = match name {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let number = match name.strip_prefix("#x") {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => name.strip_prefix('#')?.parse().ok()?,
                };
                char::from_u32(number)?
            }
        };
        out.push(character);
        rest = &entity[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A listing as MinIO answers it, with its escaped ETag.
    const LISTING: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>probe</Name><Prefix>notes/b/</Prefix><KeyCount>2</KeyCount><MaxKeys>2</MaxKeys><IsTruncated>true</IsTruncated><Contents><Key>notes/b/99</Key><ETag>&#34;f97c5d29&#34;</ETag><Size>3</Size></Contents><Contents><Key>notes/b/98</Key><Size>4</Size></Contents><NextContinuationToken>1x&amp;y</NextContinuationToken></ListBucketResult>"#;

    #[test]
    fn reads_the_keys_of_a_listing_and_whether_it_goes_on() {
        assert_eq!(all(LISTING, "Key").unwrap(), ["notes/b/99", "notes/b/98"]);
        assert_eq!(first(LISTING, "IsTruncated").as_deref(), Some("true"));
        assert_eq!(first(LISTING, "NextContinuationToken").as_deref(), Some("1x&y"));
        assert_eq!(first(LISTING, "ETag").as_deref(), Some("\"f97c5d29\""));
        assert_eq!(first(LISTING, "Owner"), None);
    }

    #[test]
    fn reads_a_refusal() {
        let refusal = "<Error><Code>PreconditionFailed</Code><Message>At least one of the pre-conditions you specified did not hold</Message></Error>";
        assert_eq!(first(refusal, "Code").as_deref(), Some("PreconditionFailed"));
        assert!(first(refusal, "Message").unwrap().starts_with("At least one"));
    }

    // A listing of a collection as Apache's mod_dav answers it.
    const MULTISTATUS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:ns0="DAV:">
<D:response xmlns:lp1="DAV:">
<D:href>/sp%20ace/b/</D:href>
<D:propstat>
<D:prop>
<lp1:resourcetype><D:collection/></lp1:resourcetype>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
</D:response>
<D:response xmlns:lp1="DAV:">
<D:href>/sp%20ace/b/00000000000000000005</D:href>
<D:propstat>
<D:prop>
<lp1:resourcetype/>
</D:prop>
<D:status>HTTP/1.1 200 OK</D:status>
</D:propstat>
</D:response>
</D:multistatus>"#;

    #[test]
    fn reads_the_addresses_of_a_webdav_listing_whatever_the_prefix() {
        assert_eq!(local(MULTISTATUS, "href").unwrap(), ["/sp%20ace/b/", "/sp%20ace/b/00000000000000000005"]);
        assert_eq!(local(MULTISTATUS, "status").unwrap().len(), 2);
        // The same, as a server with another prefix - or none - answers it.
        let other = r#"<d:multistatus xmlns:d="DAV:"><d:response><d:href>/a/b&amp;c</d:href></d:response><response xmlns="DAV:"><href>/a/d</href></response></d:multistatus>"#;
        assert_eq!(local(other, "href").unwrap(), ["/a/b&c", "/a/d"]);
        // An element whose name only ends the same is another element.
        assert_eq!(local("<D:hrefs>x</D:hrefs><D:xhref>y</D:xhref>", "href").unwrap(), Vec::<String>::new());
        assert_eq!(local("<D:href>never closed", "href"), None);
        assert_eq!(local("<D:href>a &bogus</D:href>", "href"), None);
    }

    #[test]
    fn unescapes_entities_and_refuses_what_is_not_one() {
        assert_eq!(
            unescape("a &lt;b&gt; &amp; &quot;c&quot; &apos;d&apos; &#65;&#x42;").unwrap(),
            "a <b> & \"c\" 'd' AB"
        );
        assert_eq!(unescape("&nbsp;"), None);
        assert_eq!(unescape("a & b"), None);
        assert_eq!(all("<Key>a &bogus</Key>", "Key"), None);
        assert_eq!(all("<Key>never closed", "Key"), None);
    }
}
