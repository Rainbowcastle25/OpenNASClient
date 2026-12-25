//! Bounded, streaming parser for PROPFIND metadata.

use opennas_core::ErrorKind;
use quick_xml::{
    NsReader,
    escape::resolve_xml_entity,
    events::{BytesStart, Event},
    name::ResolveResult,
};
use reqwest::StatusCode;
use tokio::io::{AsyncBufRead, AsyncReadExt};

use crate::{
    TransportError,
    metadata::{Metadata, parse_etag, parse_length, parse_modified},
};

/// How much of a response is read before the rest is ignored.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bounds {
    pub(crate) bytes: u64,
    pub(crate) responses: usize,
}

/// One object. Servers answer in well under a kilobyte.
pub(crate) const STAT: Bounds = Bounds {
    bytes: 8 * 1024 * 1024,
    responses: 10_000,
};

/// One folder. Apache needs about 450 bytes per entry, so the size decides first.
pub(crate) const LISTING: Bounds = Bounds {
    bytes: 32 * 1024 * 1024,
    responses: 100_000,
};

const MAX_DEPTH: usize = 32;

#[derive(Debug, Default)]
pub(crate) struct DavResponse {
    pub(crate) href: Option<String>,
    pub(crate) status: Option<StatusCode>,
    pub(crate) metadata: Metadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tag {
    MultiStatus,
    Response,
    Href,
    ResponseStatus,
    Propstat,
    PropStatus,
    Prop,
    ResourceType,
    Collection,
    Length,
    Etag,
    Modified,
    Other,
}

impl Tag {
    fn child(self, name: &str) -> Self {
        match (self, name) {
            (Self::MultiStatus, "response") => Self::Response,
            (Self::Response, "href") => Self::Href,
            (Self::Response, "status") => Self::ResponseStatus,
            (Self::Response, "propstat") => Self::Propstat,
            (Self::Propstat, "status") => Self::PropStatus,
            (Self::Propstat, "prop") => Self::Prop,
            (Self::Prop, "resourcetype") => Self::ResourceType,
            (Self::ResourceType, "collection") => Self::Collection,
            (Self::Prop, "getcontentlength") => Self::Length,
            (Self::Prop, "getetag") => Self::Etag,
            (Self::Prop, "getlastmodified") => Self::Modified,
            _ => Self::Other,
        }
    }

    fn is_text(self) -> bool {
        matches!(
            self,
            Self::Href
                | Self::ResponseStatus
                | Self::PropStatus
                | Self::Length
                | Self::Etag
                | Self::Modified
        )
    }
}

pub(crate) fn limit_error() -> TransportError {
    TransportError::new(
        ErrorKind::Permanent,
        "WebDAV multistatus exceeds the size limit",
    )
}

fn read_error(error: &quick_xml::Error) -> TransportError {
    match error {
        // The transport wraps its own error to pass it through the reader.
        quick_xml::Error::Io(error) => error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<TransportError>())
            .cloned()
            .unwrap_or_else(|| {
                TransportError::new(ErrorKind::Transient, "WebDAV network or transfer failed")
            }),
        _ => TransportError::malformed(),
    }
}

/// Reads responses as they arrive, without holding the body in memory. Returns
/// false when a bound stopped it early: `consume` then saw every complete
/// response before that point. Anything malformed up to there is still an error.
pub(crate) async fn parse(
    body: impl AsyncBufRead + Unpin,
    bounds: Bounds,
    mut consume: impl FnMut(DavResponse) -> Result<(), TransportError>,
) -> Result<bool, TransportError> {
    let mut reader = NsReader::from_reader(body.take(bounds.bytes));
    reader.config_mut().expand_empty_elements = true;
    let mut parser = Parser::default();
    let mut buffer = Vec::new();

    loop {
        buffer.clear();
        let (namespace, event) = match reader.read_event_into_async(&mut buffer).await {
            Ok(event) => reader.resolver().resolve_event(event),
            // The reader consumes one token at a time, so with nothing left to
            // read, the token it rejected is the one the bound cut in half.
            Err(_) if reader.get_ref().limit() == 0 => return Ok(false),
            Err(error) => return Err(read_error(&error)),
        };
        match event {
            Event::Start(element) => {
                if parser.count == bounds.responses && parser.begins_response(&namespace, &element)
                {
                    return Ok(false);
                }
                parser.start(namespace, &element)?;
            }
            Event::End(_) => {
                if let Some(response) = parser.end()? {
                    consume(response)?;
                }
            }
            Event::Text(text) => parser.text(&text)?,
            Event::CData(text) if !parser.stack.is_empty() => parser.text(&text)?,
            Event::GeneralRef(reference) if !parser.stack.is_empty() => {
                if let Some(character) = reference
                    .resolve_char_ref()
                    .map_err(|_| TransportError::malformed())?
                {
                    let mut buffer = [0; 4];
                    parser.text(character.encode_utf8(&mut buffer))?;
                } else {
                    let text =
                        resolve_xml_entity(&reference).ok_or_else(TransportError::malformed)?;
                    parser.text(text)?;
                }
            }
            Event::Decl(decl) if !parser.root_seen && !parser.declaration_seen => {
                let encoding = decl
                    .encoding()
                    .transpose()
                    .map_err(|_| TransportError::malformed())?;
                if encoding.is_some_and(|value| !value.eq_ignore_ascii_case("UTF-8")) {
                    return Err(TransportError::malformed());
                }
                parser.declaration_seen = true;
            }
            Event::Comment(_) | Event::PI(_) => {}
            Event::Eof if parser.root_seen && parser.stack.is_empty() => return Ok(true),
            Event::Eof if reader.get_ref().limit() == 0 => return Ok(false),
            _ => return Err(TransportError::malformed()),
        }
    }
}

#[derive(Default)]
struct Parser {
    stack: Vec<Tag>,
    root_seen: bool,
    declaration_seen: bool,
    count: usize,
    text: String,
    response: DavResponse,
    propstat: Metadata,
    prop_status: Option<StatusCode>,
}

impl Parser {
    fn begins_response(&self, namespace: &ResolveResult<'_>, element: &BytesStart<'_>) -> bool {
        self.stack == [Tag::MultiStatus]
            && matches!(namespace, ResolveResult::Bound(ns) if ns.as_ref() == "DAV:")
            && element.local_name().as_ref() == "response"
    }

    fn start(
        &mut self,
        namespace: ResolveResult<'_>,
        element: &BytesStart<'_>,
    ) -> Result<(), TransportError> {
        if self.stack.len() == MAX_DEPTH {
            return Err(TransportError::malformed());
        }
        let dav = match namespace {
            ResolveResult::Bound(ns) => ns.as_ref() == "DAV:",
            ResolveResult::Unbound => false,
            ResolveResult::Unknown(_) => return Err(TransportError::malformed()),
        };
        let name = element.local_name();
        let name = name.as_ref();
        let tag = match self.stack.last() {
            Some(parent) if parent.is_text() => return Err(TransportError::malformed()),
            Some(parent) if dav => parent.child(name),
            Some(_) => Tag::Other,
            None if !self.root_seen && dav && name == "multistatus" => {
                self.root_seen = true;
                Tag::MultiStatus
            }
            None => return Err(TransportError::malformed()),
        };

        match tag {
            Tag::Response => self.count += 1,
            Tag::ResourceType => self.propstat.is_dir = Some(false),
            Tag::Collection => self.propstat.is_dir = Some(true),
            _ => {}
        }
        self.stack.push(tag);
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), TransportError> {
        match self.stack.last() {
            Some(tag) if tag.is_text() => self.text.push_str(text),
            Some(Tag::Other) => {}
            _ if text
                .bytes()
                .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n')) => {}
            _ => return Err(TransportError::malformed()),
        }
        Ok(())
    }

    fn end(&mut self) -> Result<Option<DavResponse>, TransportError> {
        let tag = self.stack.pop().ok_or_else(TransportError::malformed)?;
        match tag {
            Tag::Response => return Ok(Some(std::mem::take(&mut self.response))),
            Tag::Href => set_once(&mut self.response.href, std::mem::take(&mut self.text))?,
            Tag::ResponseStatus => set_once(&mut self.response.status, parse_status(&self.text)?)?,
            Tag::PropStatus => set_once(&mut self.prop_status, parse_status(&self.text)?)?,
            Tag::Length => self.propstat.len = parse_length(&self.text),
            Tag::Etag => self.propstat.etag = parse_etag(&self.text),
            Tag::Modified => self.propstat.modified = parse_modified(&self.text),
            Tag::Propstat => {
                let status = self
                    .prop_status
                    .take()
                    .ok_or_else(TransportError::malformed)?;
                let properties = std::mem::take(&mut self.propstat);
                if status.is_success() {
                    self.response.metadata.merge(properties);
                }
            }
            _ => {}
        }
        self.text.clear();
        Ok(None)
    }
}

fn set_once<T>(field: &mut Option<T>, value: T) -> Result<(), TransportError> {
    if field.is_some() {
        return Err(TransportError::malformed());
    }
    *field = Some(value);
    Ok(())
}

fn parse_status(text: &str) -> Result<StatusCode, TransportError> {
    let mut parts = text.split_ascii_whitespace();
    match (parts.next(), parts.next()) {
        (Some(protocol), Some(code)) if protocol.starts_with("HTTP/") => {
            StatusCode::from_bytes(code.as_bytes()).map_err(|_| TransportError::malformed())
        }
        _ => Err(TransportError::malformed()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    const BOUNDS: Bounds = Bounds {
        bytes: 64 * 1024,
        responses: 100,
    };

    /// The parsed responses, and whether the whole document was read.
    fn read(xml: &str) -> Result<(Vec<DavResponse>, bool), TransportError> {
        let mut responses = Vec::new();
        let complete = parse(xml.as_bytes(), BOUNDS, |response| {
            responses.push(response);
            Ok(())
        })
        .now_or_never()
        .unwrap()?;
        Ok((responses, complete))
    }

    fn responses(xml: &str) -> Result<Vec<DavResponse>, TransportError> {
        let (responses, complete) = read(xml)?;
        assert!(complete);
        Ok(responses)
    }

    #[test]
    fn reads_only_successful_properties_in_the_dav_namespace() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
            <d:multistatus xmlns:d="DAV:" xmlns:x="urn:example">
              <x:response><d:href>/wrong-namespace</d:href></x:response>
              <d:response>
                <d:href>/dav/Caf%C3%A9&amp;tea&#46;txt</d:href>
                <d:propstat>
                  <d:prop>
                    <d:getcontentlength>42</d:getcontentlength>
                    <x:getcontentlength>77</x:getcontentlength>
                    <d:getetag>&quot;fresh&quot;</d:getetag>
                    <d:getlastmodified>Sun, 06 Nov 1994 08:49:37 GMT</d:getlastmodified>
                    <d:resourcetype><x:collection/></d:resourcetype>
                    <x:ignored><d:getetag>unknown nested prop</d:getetag></x:ignored>
                  </d:prop>
                  <d:status>HTTP/1.1 200 OK</d:status>
                </d:propstat>
                <d:propstat xmlns="DAV:">
                  <prop><resourcetype><collection/></resourcetype><getcontentlength>99</getcontentlength></prop>
                  <status>HTTP/1.1 404 Not Found</status>
                </d:propstat>
              </d:response>
            </d:multistatus>"#;
        let parsed = responses(xml).unwrap();
        assert_eq!(parsed.len(), 1);
        let response = &parsed[0];
        assert_eq!(response.href.as_deref(), Some("/dav/Caf%C3%A9&tea.txt"));
        assert_eq!(response.metadata.is_dir, Some(false));
        assert_eq!(response.metadata.len, Some(42));
        assert_eq!(response.metadata.etag.as_deref(), Some("\"fresh\""));
        assert_eq!(
            response.metadata.modified.unwrap().unix_timestamp(),
            784_111_777
        );
    }

    #[test]
    fn distinguishes_collection_elements_from_empty_resource_types() {
        let parsed = responses(r#"<multistatus xmlns="DAV:">
            <response><href>/dav/dir/</href><propstat>
              <status>HTTP/1.1 200 OK</status><prop><resourcetype><collection /></resourcetype></prop>
            </propstat></response>
            <response><href>/dav/file</href><propstat>
              <prop><resourcetype /></prop><status>HTTP/1.1 200 OK</status>
            </propstat></response>
            </multistatus>"#).unwrap();
        assert_eq!(parsed[0].metadata.is_dir, Some(true));
        assert_eq!(parsed[1].metadata.is_dir, Some(false));
    }

    #[test]
    fn rejects_dtds_undefined_entities_and_malformed_documents() {
        for xml in [
            r#"<!DOCTYPE multistatus [<!ENTITY secret SYSTEM "file:///etc/passwd">]>
               <multistatus xmlns="DAV:"/>"#,
            r#"<multistatus xmlns="DAV:"><response><href>&custom;</href></response></multistatus>"#,
            r#"<multistatus xmlns="urn:example"/>"#,
            r#"<multistatus xmlns="DAV:"/><multistatus xmlns="DAV:"/>"#,
            r#"<multistatus xmlns="DAV:"><response></multistatus>"#,
            r#"<multistatus xmlns="DAV:"><response/>"#,
            r#"<multistatus xmlns="DAV:"><response><href>/dav/<other/>file</href></response></multistatus>"#,
        ] {
            assert!(responses(xml).is_err(), "{xml}");
        }
    }

    #[test]
    fn reads_up_to_a_bound_and_reports_the_rest_as_missing() {
        let prefix = r#"<multistatus xmlns="DAV:">"#;
        let suffix = "</multistatus>";
        let limit = BOUNDS.bytes as usize;

        let padding = " ".repeat(limit - prefix.len() - suffix.len());
        assert!(read(&format!("{prefix}{padding}{suffix}")).unwrap().1);
        assert!(!read(&format!("{prefix}{padding} {suffix}")).unwrap().1);

        // The cut can land anywhere: in a tag, an attribute, text, an entity, a
        // comment or a multi-byte character. Only whole responses come out.
        let entry =
            r#"<response a="b>c"><href>/dav/é&amp;x</href><!-- x --><![CDATA[ ]]></response>"#;
        let first = "<response><href>/dav/first</href></response>";
        for shift in 0..=entry.len() {
            let padding = " ".repeat(limit - prefix.len() - first.len() - shift);
            let xml = format!("{prefix}{first}{padding}{entry}{suffix}");
            let (found, complete) = read(&xml).unwrap();
            assert!(!complete, "{shift}");
            assert_eq!(found.len(), 1 + usize::from(shift == entry.len()));
        }
        let broken = format!("{prefix}{first}</other>{}", " ".repeat(limit));
        assert!(read(&broken).is_err());

        let max = "<response/>".repeat(BOUNDS.responses);
        let (found, complete) = read(&format!("{prefix}{max}{suffix}")).unwrap();
        assert!(complete && found.len() == BOUNDS.responses);
        let (found, complete) = read(&format!("{prefix}{max}<response/>{suffix}")).unwrap();
        assert!(!complete && found.len() == BOUNDS.responses);
    }

    #[test]
    fn caps_xml_depth() {
        let depth = format!(
            r#"<multistatus xmlns="DAV:">{}{}</multistatus>"#,
            "<x>".repeat(MAX_DEPTH),
            "</x>".repeat(MAX_DEPTH)
        );
        assert!(responses(&depth).is_err());
    }
}
