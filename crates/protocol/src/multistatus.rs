//! Bounded, event-based parser for PROPFIND metadata.

use quick_xml::{
    NsReader,
    escape::resolve_xml_entity,
    events::{BytesStart, Event},
    name::ResolveResult,
};
use reqwest::StatusCode;

use crate::{
    TransportError,
    metadata::{Metadata, parse_etag, parse_length, parse_modified},
};

pub(crate) const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_RESPONSES: usize = 10_000;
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

pub(crate) fn body_limit_error() -> TransportError {
    TransportError::new(
        opennas_core::ErrorKind::Permanent,
        "WebDAV multistatus exceeds 8 MiB",
    )
}

pub(crate) fn response_limit_error() -> TransportError {
    TransportError::new(
        opennas_core::ErrorKind::Permanent,
        "WebDAV multistatus exceeds 10000 responses",
    )
}

pub(crate) fn parse(
    body: &[u8],
    mut consume: impl FnMut(DavResponse) -> Result<(), TransportError>,
) -> Result<(), TransportError> {
    if body.len() > MAX_BODY_BYTES {
        return Err(body_limit_error());
    }
    let xml = str::from_utf8(body).map_err(|_| TransportError::malformed())?;
    let mut reader = NsReader::from_str(xml);
    reader.config_mut().expand_empty_elements = true;
    let mut parser = Parser::default();

    loop {
        let (namespace, event) = reader
            .read_resolved_event()
            .map_err(|_| TransportError::malformed())?;
        match event {
            Event::Start(element) => parser.start(namespace, &element)?,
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
            Event::Eof if parser.root_seen && parser.stack.is_empty() => return Ok(()),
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
            Tag::Response => {
                self.count += 1;
                if self.count > MAX_RESPONSES {
                    return Err(response_limit_error());
                }
            }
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
    use super::*;

    fn responses(xml: &str) -> Result<Vec<DavResponse>, TransportError> {
        let mut responses = Vec::new();
        parse(xml.as_bytes(), |response| {
            responses.push(response);
            Ok(())
        })?;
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
    fn caps_body_size_xml_depth_and_response_count() {
        let prefix = r#"<multistatus xmlns="DAV:">"#;
        let suffix = "</multistatus>";

        let padding = " ".repeat(MAX_BODY_BYTES - prefix.len() - suffix.len());
        assert!(responses(&format!("{prefix}{padding}{suffix}")).is_ok());
        assert!(responses(&format!("{prefix}{padding} {suffix}")).is_err());

        let depth = format!(
            "{prefix}{}{}{suffix}",
            "<x>".repeat(MAX_DEPTH),
            "</x>".repeat(MAX_DEPTH)
        );
        assert!(responses(&depth).is_err());

        let max = "<response/>".repeat(MAX_RESPONSES);
        assert_eq!(
            responses(&format!("{prefix}{max}{suffix}")).unwrap().len(),
            MAX_RESPONSES
        );
        assert!(responses(&format!("{prefix}{max}<response/>{suffix}")).is_err());
    }
}
