//! The little XML `WebDAV` carries, read for what Xmip needs from it: the
//! members a multistatus lists, and the token a LOCK grants.
//!
//! Read with the estate's flat scan (`codec::xml`): elements by local name
//! whatever prefix the server chose — `D:`, `d:`, none — a `response`
//! nested inside a `response` stepped over, entities read as every XML
//! reader in the estate reads them. Markup in a CDATA section is not
//! understood, and no `WebDAV` server puts it there.

use codec::xml::{content, elements, text};
use transport::error::Result;

/// What PROPFIND said about one member: its href, whether it is a
/// collection, whether an active lock was reported on it, and its stamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub href: String,
    pub collection: bool,
    pub locked: bool,
    /// What changes whenever the member is written again: its `getetag`,
    /// or else its `getlastmodified` with its `getcontentlength` (RFC 4918
    /// section 15); `None` where the server reported neither.
    pub stamp: Option<String>,
    /// When it was last written, in nanoseconds since the Unix epoch: its
    /// `getlastmodified` (RFC 4918 section 15.7), where it reported one.
    pub modified: Option<i128>,
}

/// The members of a multistatus body, one per `<D:response>`.
///
/// # Errors
///
/// An href holds an entity XML does not define, or the body is broken or
/// cut short.
pub fn members(xml: &str) -> Result<Vec<Member>> {
    let mut members = Vec::new();
    for response in elements(xml, "response") {
        let response = response?.content();
        if let Some(href) = content(response, "href")? {
            members.push(member(response, href)?);
        }
    }
    Ok(members)
}

/// The member one `<D:response>` lists under `href`.
fn member(response: &str, href: &str) -> Result<Member> {
    Ok(Member {
        href: codec::xml::unescape(href.trim())?,
        collection: content(response, "collection")?.is_some(),
        locked: content(response, "activelock")?.is_some(),
        stamp: stamp(response)?,
        modified: text(response, "getlastmodified")?
            .as_deref()
            .and_then(transport::listed::http_date),
    })
}

/// A member's `getetag`, or else its `getlastmodified` and
/// `getcontentlength` together, or `None` where it reported none of them.
fn stamp(response: &str) -> Result<Option<String>> {
    let read = |name| -> Result<Option<String>> {
        Ok(text(response, name)?
            .map(trimmed)
            .filter(|value| !value.is_empty()))
    };
    if let Some(tag) = read("getetag")? {
        return Ok(Some(tag));
    }
    Ok(
        match (read("getlastmodified")?, read("getcontentlength")?) {
            (None, None) => None,
            (modified, length) => {
                let mut stamp = modified.unwrap_or_default();
                stamp.push(' ');
                stamp.push_str(length.as_deref().unwrap_or_default());
                Some(stamp)
            }
        },
    )
}

/// `value` with the white space about it taken off, in place.
fn trimmed(mut value: String) -> String {
    value.truncate(value.trim_end().len());
    // Its end trimmed, a value of white space alone is empty now: it starts
    // at 0.
    let start = value.find(|c: char| !c.is_whitespace()).unwrap_or_default();
    value.drain(..start);
    value
}

/// The lock token a LOCK response carries: `<D:locktoken><D:href>`.
///
/// # Errors
///
/// The token holds an entity XML does not define, or the body is broken or
/// cut short before it.
pub fn lock_token(xml: &str) -> Result<Option<String>> {
    let Some(token) = content(xml, "locktoken")? else {
        return Ok(None);
    };
    let Some(href) = content(token, "href")? else {
        return Ok(None);
    };
    Ok(Some(codec::xml::unescape(href.trim())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn a_multistatus_yields_its_members_and_a_lock_its_token() {
        let xml = r#"<?xml version="1.0"?><D:multistatus xmlns:D="DAV:">
            <D:response><D:href>/orders/</D:href><D:propstat><D:prop>
              <D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat></D:response>
            <d:response><d:href>/orders/a&amp;b.edi</d:href><d:propstat><d:prop>
              <d:resourcetype/><d:lockdiscovery><d:activelock/></d:lockdiscovery>
              <d:getetag>"7"</d:getetag><d:getcontentlength>3</d:getcontentlength>
              </d:prop></d:propstat></d:response>
            <response><href>/orders/2.edi</href><propstat><prop><resourcetype/>
              <getlastmodified>Sun, 04 Oct 2026 08:00:00 GMT</getlastmodified>
              <getcontentlength>12</getcontentlength>
              </prop></propstat></response></D:multistatus>"#;
        let members = members(xml).expect("read");
        let [collection, locked, written] = members.as_slice() else {
            panic!("three members: {members:?}");
        };
        assert!(collection.collection);
        assert_eq!(locked.href, "/orders/a&b.edi");
        assert!(!locked.collection);
        assert!(locked.locked);
        assert!(!written.locked);
        assert_eq!(written.href, "/orders/2.edi");
        assert_eq!(collection.stamp, None);
        assert_eq!(locked.stamp.as_deref(), Some("\"7\""), "the ETag first");
        assert_eq!(
            written.stamp.as_deref(),
            Some("Sun, 04 Oct 2026 08:00:00 GMT 12"),
            "else when it was written, and how long it is"
        );
        assert_eq!(
            written.modified,
            Some(1_791_100_800_000_000_000),
            "when it was written"
        );
        assert_eq!(locked.modified, None, "not reported");
        let lock = r#"<D:prop xmlns:D="DAV:"><D:lockdiscovery><D:activelock>
            <D:locktoken><D:href>opaquelocktoken:7</D:href></D:locktoken>
            </D:activelock></D:lockdiscovery></D:prop>"#;
        assert_eq!(
            lock_token(lock).expect("read").as_deref(),
            Some("opaquelocktoken:7")
        );
        assert_matches!(lock_token("<D:prop/>"), Ok(None));
        assert!(
            super::members(
                "<D:multistatus><D:response><D:href>/a</D:href></D:response><D:response>"
            )
            .is_err(),
            "a listing cut short is not all there is"
        );
    }
}
