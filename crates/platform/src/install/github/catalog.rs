//! One observation of the official release collection. Only archive metadata survives a page.

use std::collections::BTreeMap;
use std::io::Read;

use fluent_uri::{Uri, UriRef};
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer};
use ureq::http::HeaderValue;

use super::{GitHubReleases, decode, read_failure, role_entry};
use crate::{CatalogError, CatalogFault, Published, ReleaseCatalog, Role, Version, sort_published};

const PAGE_BYTES: u64 = 8 * 1024 * 1024;
const PAGE_SIZE: usize = 100;
const MAX_PAGES: u32 = 100;

#[derive(Deserialize)]
struct Row {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Object<Asset>>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
}

/// Serde structs also accept positional sequences. GitHub requires named fields.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct Named<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Named<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a GitHub JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        decoder.deserialize_map(Named(std::marker::PhantomData))
    }
}

impl ReleaseCatalog for GitHubReleases {
    fn releases(&self, role: Role, target: &'static str) -> Result<Vec<Published>, CatalogError> {
        let repository = role_entry(role).repository;
        // Fleet publishes Hub and Runner together. A partially uploaded tag must
        // not win discovery for either role, even if its own archive is ready.
        let archives: Vec<_> = Role::ALL
            .into_iter()
            .map(role_entry)
            .filter(|entry| entry.repository == repository)
            .map(|entry| format!("{}-{target}.tar.xz", entry.executable))
            .collect();
        let mut found = BTreeMap::new();
        for page in 1..=MAX_PAGES {
            let more = self
                .catalog_page(repository, page, &archives, &mut found)
                .map_err(|cause| CatalogError {
                    repository,
                    page,
                    cause,
                })?;
            if !more {
                break;
            }
        }
        let mut releases: Vec<_> = found.into_values().collect();
        sort_published(&mut releases);
        Ok(releases)
    }
}

impl GitHubReleases {
    fn catalog_page(
        &self,
        repository: &str,
        page: u32,
        archives: &[String],
        found: &mut BTreeMap<String, Published>,
    ) -> Result<bool, CatalogFault> {
        let (_, api) = self.check_inputs().map_err(CatalogFault::Source)?;
        let url = format!(
            "{}/repos/{repository}/releases?per_page={PAGE_SIZE}&page={page}",
            api.url
        );
        let response = self.api_get(api, &url).map_err(CatalogFault::Source)?;
        if response.status == 404 {
            return Err(CatalogFault::RepositoryUnavailable);
        }
        let more = has_next(&response.links, page)?;
        if more && page == MAX_PAGES {
            return Err(CatalogFault::Limit);
        }
        let mut bytes = Vec::new();
        response
            .body
            .take(PAGE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| CatalogFault::Source(read_failure(&url, &error)))?;
        if bytes.len() as u64 > PAGE_BYTES {
            return Err(CatalogFault::Limit);
        }
        let rows: Vec<Object<Row>> =
            serde_json::from_slice(&bytes).map_err(|_| CatalogFault::InvalidPage)?;
        if rows.len() > PAGE_SIZE {
            return Err(CatalogFault::Limit);
        }
        if more && rows.is_empty() {
            return Err(CatalogFault::InvalidPage);
        }
        for Object(row) in rows {
            if row.draft
                || !archives.iter().all(|archive| {
                    row.assets
                        .iter()
                        .any(|Object(a)| a.name == *archive && a.state == "uploaded")
                })
            {
                continue;
            }
            let Some(version) = row
                .tag_name
                .strip_prefix('v')
                .and_then(|s| Version::parse(s).ok())
            else {
                continue;
            };
            let prerelease = row.prerelease || version.as_str().contains('-');
            let published = Published {
                version,
                prerelease,
            };
            if let Some(previous) = found.insert(row.tag_name, published)
                && previous.prerelease != prerelease
            {
                return Err(CatalogFault::ConflictingTag(previous.version));
            }
        }
        Ok(more)
    }
}

/// Parse GitHub's comma-separated links, including repeated header fields. A target
/// is evidence for the next page number only, never a request destination.
fn has_next(links: &[HeaderValue], page: u32) -> Result<bool, CatalogFault> {
    let mut next = None;
    for field in links {
        let mut text = field.to_str().map_err(|_| CatalogFault::InvalidPage)?;
        loop {
            let (target, params) = text
                .trim_start()
                .strip_prefix('<')
                .and_then(|s| s.split_once('>'))
                .ok_or(CatalogFault::InvalidPage)?;
            // RFC 8288 §3.1: targets are URI references, not necessarily absolute
            // URLs. Never resolve them; only the query contributes to traversal.
            let uri = UriRef::parse(target).map_err(|_| CatalogFault::InvalidPage)?;
            let http = uri.scheme().is_some_and(|scheme| {
                scheme.as_str().eq_ignore_ascii_case("http")
                    || scheme.as_str().eq_ignore_ascii_case("https")
            });
            if (http && uri.authority().is_none())
                || uri.authority().is_some_and(|a| a.host().is_empty())
            {
                return Err(CatalogFault::InvalidPage);
            }
            let (is_next, rest) = relation(params)?;
            if is_next {
                let query = uri.query().ok_or(CatalogFault::InvalidPage)?;
                if !matches_page(query.as_str(), page + 1)
                    || next.replace(target).is_some_and(|prior| prior != target)
                {
                    return Err(CatalogFault::InvalidPage);
                }
            }
            if rest.is_empty() {
                break;
            }
            text = rest.strip_prefix(',').ok_or(CatalogFault::InvalidPage)?;
        }
    }
    Ok(next.is_some())
}

/// Split before percent decoding so encoded separators remain parameter data.
fn matches_page(query: &str, expected: u32) -> bool {
    let mut found = false;
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        if decode(name).as_deref() == Some("page") {
            if found || decode(value).as_deref() != Some(expected.to_string().as_str()) {
                return false;
            }
            found = true;
        }
    }
    found
}

/// HTTP token syntax (RFC 9110 §5.6.2) applies to every parameter name and
/// unquoted value, including extensions we don't interpret.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Consume one value, leaving the delimiter for the enclosing parameter or
/// link list. Inside a quoted string only an unescaped quote ends the value.
fn parameter_value(text: &str) -> Result<(&str, &str), CatalogFault> {
    let Some(quoted) = text.strip_prefix('"') else {
        let (value, rest) = text.split_at(text.find([';', ',']).unwrap_or(text.len()));
        let value = value.trim_end();
        return is_token(value)
            .then_some((value, rest))
            .ok_or(CatalogFault::InvalidPage);
    };
    let mut chars = quoted.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => return Ok((&quoted[..index], &quoted[index + 1..])),
            '\\' => {
                chars.next().ok_or(CatalogFault::InvalidPage)?;
            }
            _ => {}
        }
    }
    Err(CatalogFault::InvalidPage)
}

/// RFC 8288 §3: extension parameters can stand alone. The relation requires
/// a value, and the entire list must be valid even after finding `next`.
fn relation(params: &str) -> Result<(bool, &str), CatalogFault> {
    let mut relation = None;
    let mut rest = params.trim_start();
    while let Some(param) = rest.strip_prefix(';') {
        let (name, tail) = param.split_at(param.find(['=', ';', ',']).unwrap_or(param.len()));
        let name = name.trim();
        if !is_token(name) {
            return Err(CatalogFault::InvalidPage);
        }
        let Some(value) = tail.strip_prefix('=') else {
            if name.eq_ignore_ascii_case("rel") {
                return Err(CatalogFault::InvalidPage);
            }
            rest = tail;
            continue;
        };
        let (value, tail) = parameter_value(value.trim_start())?;
        rest = tail.trim_start();
        if name.eq_ignore_ascii_case("rel") && relation.replace(value).is_some() {
            return Err(CatalogFault::InvalidPage);
        }
    }
    let rel = relation.ok_or(CatalogFault::InvalidPage)?;
    // Remove quoted-pair escapes only after finding the parameter boundaries.
    let mut chars = rel.chars();
    let mut rel = String::new();
    while let Some(ch) = chars.next() {
        rel.push(if ch == '\\' {
            chars.next().ok_or(CatalogFault::InvalidPage)?
        } else {
            ch
        });
    }
    if rel.trim().is_empty() {
        return Err(CatalogFault::InvalidPage);
    }
    let mut next = false;
    for kind in rel.split_ascii_whitespace() {
        // Registered names are case insensitive; extension relations are URIs.
        let registered = kind.as_bytes()[0].is_ascii_alphabetic()
            && kind
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'));
        if !registered && Uri::parse(kind).is_err() {
            return Err(CatalogFault::InvalidPage);
        }
        next |= kind.eq_ignore_ascii_case("next");
    }
    Ok((next, rest))
}
