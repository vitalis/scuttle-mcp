//! Settings read from the environment, once, at startup.

use std::{ffi::OsString, net::IpAddr, sync::Arc};

use ipnet::IpNet;
use reqwest::Url;

use crate::http_url;

const SEARCH_URL: &str = "SCUTTLE_MCP_SEARCH_URL";
const LOCAL_RENDER: &str = "SCUTTLE_MCP_LOCAL_RENDER";
const BLOCK: &str = "SCUTTLE_MCP_BLOCK";
const DEFAULT_SEARCH_URL: &str = "http://127.0.0.1:18888/search";
#[derive(Debug)]
pub struct Config {
    pub search_endpoint: Url,
    /// Whether `render_js` may read pages on this machine.
    pub local_render: bool,
    /// Addresses no caller-supplied URL may reach.
    pub block: Arc<[IpNet]>,
}

impl Config {
    /// An error says why the server must not start, and names the setting.
    pub fn load(read: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let local_render = match read(LOCAL_RENDER) {
            None => false,
            Some(value) if value == "1" => true,
            Some(_) => return Err(format!("{LOCAL_RENDER} must be unset or 1")),
        };
        let block = match read(BLOCK) {
            None => Vec::new(),
            Some(value) => block_list(
                &value
                    .into_string()
                    .map_err(|_| format!("{BLOCK} is not valid Unicode"))?,
            )?,
        }
        .into();
        // A value that is not Unicode must not be mistaken for an unset one.
        let search_url = match read(SEARCH_URL) {
            None => DEFAULT_SEARCH_URL.to_owned(),
            Some(value) => value
                .into_string()
                .map_err(|_| format!("{SEARCH_URL} is not valid Unicode"))?,
        };
        let search_endpoint =
            http_url(&search_url).map_err(|error| format!("{SEARCH_URL}: {error}"))?;
        Ok(Config {
            search_endpoint,
            local_render,
            block,
        })
    }
}

/// Comma-separated addresses and CIDR ranges. An empty value lists nothing.
fn block_list(value: &str) -> Result<Vec<IpNet>, String> {
    if value.is_empty() {
        return Ok(Vec::new());
    }
    value
        .split(',')
        .map(str::trim)
        .map(|item| {
            block_entry(item).ok_or_else(|| {
                format!(
                    "{BLOCK} has an invalid entry {item:?}: use comma-separated IP addresses \
                     or CIDR ranges such as 203.0.114.0/24, with no host bits set"
                )
            })
        })
        .collect()
}

/// `std` reads the address because `ipnet`'s own parser accepts leading zeros as
/// decimal, which other tools read as octal.
fn block_entry(item: &str) -> Option<IpNet> {
    let (address, length) = match item.split_once('/') {
        Some((address, length)) => (address, Some(length)),
        None => (item, None),
    };
    let address: IpAddr = address.parse().ok()?;
    let length = match length {
        None if address.is_ipv4() => 32,
        None => 128,
        Some(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => digits.parse().ok()?,
        Some(_) => return None,
    };
    let range = IpNet::new(address, length).ok()?;
    if range.addr() != range.network() {
        return None;
    }
    // Mapped addresses are connected to over IPv4, so such a range means IPv4.
    if let IpAddr::V6(address) = address
        && let Some(mapped) = address.to_ipv4_mapped()
        && length >= 96
    {
        return IpNet::new(mapped.into(), length - 96).ok();
    }
    Some(range)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    fn load(settings: &[(&str, OsString)]) -> Result<Config, String> {
        Config::load(|name| {
            settings
                .iter()
                .find(|(set, _)| *set == name)
                .map(|(_, value)| value.clone())
        })
    }

    fn not_unicode() -> OsString {
        OsString::from_vec(b"1\xff".to_vec())
    }

    #[test]
    fn nothing_set_means_no_local_rendering_and_the_default_search_endpoint() {
        let config = load(&[]).unwrap();
        assert!(!config.local_render);
        assert_eq!(config.search_endpoint.as_str(), DEFAULT_SEARCH_URL);
    }

    #[test]
    fn only_exactly_one_switches_local_rendering_on() {
        assert!(load(&[(LOCAL_RENDER, "1".into())]).unwrap().local_render);
        let others = ["", "0", "false", "true", "yes", "on", " 1", "1 ", "11"];
        for value in others
            .map(OsString::from)
            .into_iter()
            .chain([not_unicode()])
        {
            let error = load(&[(LOCAL_RENDER, value.clone())]).unwrap_err();
            assert!(error.starts_with(LOCAL_RENDER), "{value:?}: {error}");
        }
    }

    fn block_list(value: &str) -> Vec<String> {
        let config = load(&[(BLOCK, value.into())]).unwrap();
        config.block.iter().map(IpNet::to_string).collect()
    }

    #[test]
    fn the_block_list_takes_addresses_and_ranges() {
        assert!(load(&[]).unwrap().block.is_empty());
        assert!(block_list("").is_empty());
        assert_eq!(
            block_list("8.8.8.8, 10.0.0.0/8,2001:db8::/32,::1,0.0.0.0/0"),
            [
                "8.8.8.8/32",
                "10.0.0.0/8",
                "2001:db8::/32",
                "::1/128",
                "0.0.0.0/0"
            ]
        );
        // An IPv4-mapped entry means the IPv4 addresses, which is what gets connected to.
        assert_eq!(
            block_list("::ffff:8.8.8.8,::ffff:10.0.0.0/104,::ffff:0:0/96,::/80"),
            ["8.8.8.8/32", "10.0.0.0/8", "0.0.0.0/0", "::/80"]
        );
    }

    #[test]
    fn a_doubtful_block_list_is_refused_whole() {
        let bad = [
            " ",
            ",",
            "8.8.8.8,",
            ",8.8.8.8",
            "8.8.8.8,,1.1.1.1",
            "8.8.8.8;1.1.1.1",
            "8.8.8.8 1.1.1.1",
            "example.com",
            "8.8.8.8:80",
            "[::1]",
            "fe80::1%en0",
            "fe80::%1/64",
            // Host bits set: the range meant is unclear.
            "10.1.2.3/8",
            "2001:db8::1/32",
            "::ffff:10.1.2.3/104",
            "10.0.0.0/33",
            "::/129",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.0/8/8",
            "10.0.0.0/255.0.0.0",
            // Some tools read a leading zero as octal.
            "010.0.0.1",
            "010.0.0.0/8",
            "10.0.0/8",
        ];
        for value in bad.map(OsString::from).into_iter().chain([not_unicode()]) {
            let error = load(&[(BLOCK, value.clone())]).unwrap_err();
            assert!(error.starts_with(BLOCK), "{value:?}: {error}");
        }
    }

    #[test]
    fn the_search_endpoint_is_used_or_refused_never_replaced() {
        let url = "http://127.0.0.1:9/find";
        let config = load(&[(SEARCH_URL, url.into())]).unwrap();
        assert_eq!(config.search_endpoint.as_str(), url);
        let bad = ["", "not a url", "file:///search"];
        for value in bad.map(OsString::from).into_iter().chain([not_unicode()]) {
            let error = load(&[(SEARCH_URL, value.clone())]).unwrap_err();
            assert!(error.starts_with(SEARCH_URL), "{value:?}: {error}");
        }
    }
}
