//! A direct link to a file (a .zip, .jar and so on). Pasting a link is not a yes to downloading from it: the person has to confirm
//! the address first. The download itself goes through the guarded client, which refuses a redirect to any other host.

use crate::context::Ctx;
use crate::detect::detect_source;
use crate::error::ModError;
use crate::sources::{BoxFuture, FileSpec, ModSource, Resolved, Side};
use crate::util::percent_decode;

pub struct DirectLink;

/// The file name a link gives: its last path segment, decoded, or "download" when there is none.
pub(crate) fn file_name_of(link: &str) -> String {
    let Ok(url) = url::Url::parse(link) else {
        return "download".to_owned();
    };
    let last = url.path().rsplit('/').find(|s| !s.is_empty()).unwrap_or("");
    match percent_decode(last) {
        Some(decoded) if !decoded.is_empty() => decoded,
        _ => "download".to_owned(),
    }
}

impl ModSource for DirectLink {
    fn id(&self) -> &'static str {
        "url"
    }

    fn label(&self) -> &'static str {
        "Direct link"
    }

    /// Only the link's own host may be asked. An address that doesn't read as a direct link gets no hosts, so every request is refused.
    fn hosts(&self, reference: &str) -> Vec<String> {
        match detect_source(reference) {
            Some(found) if found.source == "url" => url::Url::parse(&found.reference)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    fn resolve<'a>(
        &'a self,
        reference: &'a str,
        ctx: &'a Ctx,
    ) -> BoxFuture<'a, Result<Resolved, ModError>> {
        Box::pin(async move {
            if !ctx.trusted {
                return Err(ModError::bad(
                    "untrusted_address",
                    "Confirm you trust this address before installing from it.",
                ));
            }
            let found = detect_source(reference)
                .filter(|d| d.source == "url")
                .ok_or_else(|| {
                    ModError::bad(
                        "bad_ref",
                        "That isn't a direct download link the panel will use.",
                    )
                })?;
            let link = found.reference;
            let name = file_name_of(&link);
            // No checksum comes with a bare link, so the installer lists the file as unverified.
            Ok(Resolved {
                source: "url".to_owned(),
                reference: link.clone(),
                name: name.clone(),
                version: String::new(),
                side: Side::Both,
                files: vec![FileSpec {
                    url: link,
                    name,
                    ..FileSpec::default()
                }],
                dependencies: Vec::new(),
            })
        })
    }
}
