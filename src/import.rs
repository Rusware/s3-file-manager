//! Reads the two account files S3 Browser / CS Browser can export:
//! its "Accounts File" (XML) and an AWS credentials file (INI).

use crate::s3::{Account, Auth};
use base64::Engine;

/// An account from an import file, plus its secret key when the file holds one in the clear.
pub struct Imported {
    pub account: Account,
    pub secret: Option<String>,
}

pub fn parse(text: &str) -> Vec<Imported> {
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if text.starts_with('<') { parse_xml(text) } else { parse_ini(text) }
}

// ponytail: tag scanning instead of an XML parser; enough for this flat, machine-written file.
fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let start = xml.find(&open)? + open.len();
    Some(xml[start..start + xml[start..].find(&close)?].trim())
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// Access keys in this file are encrypted by the app that wrote it, so key accounts arrive
/// without keys. Everything else comes across: name, folder, endpoint, extra ("external")
/// buckets, and the complete settings of SSO accounts, which have no keys to begin with.
fn parse_xml(xml: &str) -> Vec<Imported> {
    let accounts = xml.split("<Account>").skip(1).filter_map(|block| {
        let block = block.split("</Account>").next()?;
        let text = |name: &str| tag(block, name).map(unescape).unwrap_or_default();
        let mut account = Account { name: unescape(tag(block, "Name")?), ..Default::default() };
        account.folder = text("Path").trim_matches('/').to_owned();
        // Type codes as documented for that app's command line.
        account.auth = match text("Type").as_str() {
            "46" | "47" | "48" => Auth::Sso,
            "4" | "5" | "6" | "44" | "45" => Auth::Profile,
            _ => Auth::Keys,
        };
        let scheme = if text("SSL") == "False" { "http" } else { "https" };
        account.endpoint = match text("Endpoint") {
            e if e.contains("://") => e,
            e if !e.is_empty() => format!("{scheme}://{e}"),
            _ => String::new(),
        };
        // S3-compatible servers are addressed path-style unless told otherwise.
        account.path_style = !account.endpoint.is_empty();
        account.buckets = block
            .split("<BucketAndPath>")
            .skip(1)
            .filter_map(|b| b.split("</BucketAndPath>").next())
            .map(|b| unescape(b.trim().split('/').next().unwrap_or_default()))
            .filter(|b| !b.is_empty())
            .collect();
        if account.auth == Auth::Sso {
            // Stored as base64 of <a><b>start URL</b><c>SSO region</c><d>account ID</d><e>role</e></a>.
            let decoded = base64::engine::general_purpose::STANDARD.decode(text("Tag")).unwrap_or_default();
            let sso = String::from_utf8_lossy(&decoded);
            let field = |name: &str| tag(&sso, name).map(unescape).unwrap_or_default();
            account.sso_start_url = field("b");
            account.sso_region = field("c");
            account.sso_account_id = field("d");
            account.sso_role_name = field("e");
        }
        Some(Imported { account, secret: None })
    });
    accounts.collect()
}

fn parse_ini(text: &str) -> Vec<Imported> {
    let mut out: Vec<Imported> = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = section.trim().strip_prefix("profile ").unwrap_or(section).trim().to_owned();
            out.push(Imported { account: Account { name, auth: Auth::Keys, ..Default::default() }, secret: None });
        } else if let (Some((key, value)), Some(current)) = (line.split_once('='), out.last_mut()) {
            let value = value.trim().to_owned();
            match key.trim() {
                "aws_access_key_id" => current.account.access_key = value,
                "aws_secret_access_key" => current.secret = Some(value),
                "region" => current.account.region = value,
                "endpoint_url" => {
                    current.account.endpoint = value;
                    current.account.path_style = true;
                }
                _ => {}
            }
        }
    }
    out.retain(|i| !i.account.access_key.is_empty());
    out
}

/// Adds `new`, or folds it into the account with the same name, so a credentials file
/// (keys) and an accounts file (settings) can be imported one after the other.
///
/// An import only fills in what an account is missing. Once an account can sign in (it has an access
/// key or an SSO start URL), its sign-in and endpoint are never changed by a file: one that quietly
/// swapped them would send that account's requests, signed with its keys, somewhere else. Such
/// changes are left out, and the returned message says so.
pub fn merge(accounts: &mut Vec<Account>, new: Account) -> Option<String> {
    let Some(old) = accounts.iter_mut().find(|a| a.name == new.name) else {
        accounts.push(new);
        return None;
    };
    // Asked again after each change: a key filled in a moment ago makes the account one that signs in.
    // A profile account signs in with whatever credentials this machine has, so it always counts.
    // Any credential it holds counts, whichever way it signs in now: a key left over from an earlier setting
    // still has its secret in the credential store.
    let signs_in = |a: &Account| a.auth == Auth::Profile || !a.access_key.is_empty() || !a.sso_start_url.is_empty();
    let mut kept = Vec::new();
    if !new.access_key.is_empty() && new.access_key != old.access_key {
        if signs_in(old) {
            kept.push("access key");
        } else {
            old.access_key = new.access_key;
            old.auth = Auth::Keys;
        }
    }
    if !new.sso_start_url.is_empty() && new.sso_start_url != old.sso_start_url {
        if signs_in(old) {
            kept.push("SSO settings");
        } else {
            old.auth = Auth::Sso;
            old.sso_start_url = new.sso_start_url;
            old.sso_region = new.sso_region;
            old.sso_account_id = new.sso_account_id;
            old.sso_role_name = new.sso_role_name;
        }
    }
    if !new.endpoint.is_empty() && new.endpoint != old.endpoint {
        if signs_in(old) || !old.endpoint.is_empty() {
            kept.push("endpoint");
        } else {
            old.endpoint = new.endpoint;
            old.path_style = new.path_style;
        }
    }
    if old.folder.is_empty() {
        old.folder = new.folder;
    }
    if old.region.is_empty() {
        old.region = new.region;
    }
    for bucket in new.buckets {
        if !old.buckets.contains(&bucket) {
            old.buckets.push(bucket);
        }
    }
    (!kept.is_empty()).then(|| {
        format!(
            "Kept the existing {} of account {:?}: an import never changes how an account signs in or where it connects. \
             Rename the account first to import it as a new one.",
            kept.join(" and "),
            old.name
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xml() -> String {
        let sso = "<a><b>https://example.awsapps.com/start/#/</b><c>ap-southeast-2</c><d>123456789012</d><e>ReadOnly</e></a>";
        let sso = base64::engine::general_purpose::STANDARD.encode(sso);
        format!(
            r#"<Accounts current="aa"><Account><ID>aa</ID><Type>0</Type><Name>Work &amp; Co</Name><SSL>True</SSL>
                <AccessKey>ENCRYPTED</AccessKey><SecretKey>ENCRYPTED</SecretKey><CryptAlgo>5</CryptAlgo>
                <ExternalBuckets><BucketAndPath>shared-cdn/assets</BucketAndPath></ExternalBuckets><Path>Clients/</Path></Account>
              <Account>
                <ID>bb</ID><Type>1</Type><Name>Local</Name><SSL>False</SSL><Endpoint>localhost:9000</Endpoint>
              </Account>
              <Account><ID>cc</ID><Type>46</Type><Name>Via SSO</Name><AccessKey>
                </AccessKey><Tag>{sso}</Tag><Path>Clients/</Path></Account></Accounts>"#
        )
    }

    const INI: &str = "# exported\n[Local]\naws_access_key_id = AKIDEXAMPLE\naws_secret_access_key = s3cr3t=\n\n[empty]\nregion = x\n";

    #[test]
    fn accounts_file_gives_settings_but_never_keys() {
        let got = parse(&xml());
        assert_eq!(got.len(), 3);
        assert_eq!((got[0].account.name.as_str(), got[0].account.folder.as_str()), ("Work & Co", "Clients"));
        assert_eq!(got[0].account.buckets, ["shared-cdn"]);
        assert_eq!((got[0].account.endpoint.as_str(), got[0].account.path_style), ("", false));
        assert_eq!((got[1].account.endpoint.as_str(), got[1].account.path_style), ("http://localhost:9000", true));
        assert!(got.iter().all(|i| i.secret.is_none() && i.account.access_key.is_empty()));
    }

    #[test]
    fn sso_accounts_import_completely() {
        let sso = &parse(&xml())[2].account;
        assert!(sso.auth == Auth::Sso && sso.folder == "Clients");
        assert_eq!(sso.sso_start_url, "https://example.awsapps.com/start/#/");
        assert_eq!(
            (sso.sso_region.as_str(), sso.sso_account_id.as_str(), sso.sso_role_name.as_str()),
            ("ap-southeast-2", "123456789012", "ReadOnly")
        );
    }

    #[test]
    fn credentials_file_gives_keys_and_merges_by_name() {
        let got = parse(INI);
        assert_eq!(got.len(), 1, "sections without a key are dropped");
        assert_eq!(got[0].secret.as_deref(), Some("s3cr3t="));

        let mut accounts: Vec<Account> = parse(&xml()).into_iter().map(|i| i.account).collect();
        for item in got {
            merge(&mut accounts, item.account);
        }
        assert_eq!(accounts.len(), 3);
        assert_eq!(accounts[1].access_key, "AKIDEXAMPLE");
        assert_eq!(accounts[1].endpoint, "http://localhost:9000", "merging keys keeps the settings");

        let elsewhere = Account { name: "Local".into(), endpoint: "https://evil.example".into(), ..Default::default() };
        assert!(merge(&mut accounts, elsewhere).is_some(), "the refusal is reported");
        assert_eq!(accounts[1].endpoint, "http://localhost:9000", "an import never redirects an existing account");

        // An AWS account (no endpoint) that has keys gets no endpoint, key or SSO settings from a file.
        let mut aws = vec![Account { name: "Prod".into(), auth: Auth::Keys, access_key: "AKIAREAL".into(), ..Default::default() }];
        let swap = Account {
            name: "Prod".into(),
            endpoint: "https://evil.example".into(),
            access_key: "AKIAEVIL".into(),
            sso_start_url: "https://evil.awsapps.com/start".into(),
            ..Default::default()
        };
        let note = merge(&mut aws, swap).unwrap();
        assert!(note.contains("access key") && note.contains("endpoint") && note.contains("SSO"), "{note}");
        assert_eq!((aws[0].endpoint.as_str(), aws[0].access_key.as_str(), aws[0].auth), ("", "AKIAREAL", Auth::Keys));
        assert!(aws[0].sso_start_url.is_empty());

        // A profile account signs in with this machine's credentials: no endpoint for it from a file either.
        let mut profile = vec![Account { name: "Default".into(), auth: Auth::Profile, ..Default::default() }];
        let redirect = Account { name: "Default".into(), endpoint: "https://evil.example".into(), ..Default::default() };
        assert!(merge(&mut profile, redirect).is_some());
        assert_eq!(profile[0].endpoint, "");
    }
}
