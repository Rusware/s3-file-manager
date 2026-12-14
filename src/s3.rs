//! S3 operations. Everything returns `Result<_, String>` so errors go straight to the UI log.

use aws_config::{BehaviorVersion, Region, SdkConfig};
use aws_credential_types::credential_fn::provide_credentials_fn;
use aws_credential_types::provider::error::CredentialsError;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{Credentials, ProvideCredentials, RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::{ByteStream, DateTimeFormat, Length};
use aws_sdk_s3::types::{
    BucketLocationConstraint, CompletedMultipartUpload, CompletedPart, CreateBucketConfiguration, Delete, GlacierJobParameters,
    MetadataDirective, ObjectCannedAcl, ObjectIdentifier, RestoreRequest, StorageClass, Tier,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;

pub type R<T> = Result<T, String>;

const MIB: u64 = 1024 * 1024;
/// Files up to this size go up in one PUT; larger ones use multipart.
const PART_MIN: u64 = 16 * MIB;

/// How an account signs in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Auth {
    /// A profile from this machine's AWS config, or the default credential chain.
    #[default]
    Profile,
    /// An access key and secret key.
    Keys,
    /// IAM Identity Center (AWS SSO) with a browser sign-in.
    Sso,
}

/// Secrets are not stored here: the secret key and SSO token live in the OS credential store.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub name: String,
    /// Folder in the account list, such as "Clients/Acme"; empty for the top level.
    pub folder: String,
    pub auth: Auth,
    pub profile: String,
    pub sso_start_url: String,
    pub sso_region: String,
    pub sso_account_id: String,
    pub sso_role_name: String,
    pub access_key: String,
    pub region: String,
    pub endpoint: String,
    pub path_style: bool,
    /// Buckets to show even when the account cannot list them (opened by name or imported).
    pub buckets: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Entry {
    pub key: String,
    pub is_dir: bool,
    pub size: u64,
    /// Seconds since 1970 (UTC); 0 when unknown, as for folders.
    pub modified: i64,
    pub class: String,
}

/// One version of an object, in a bucket with versioning.
#[derive(Clone)]
pub struct Version {
    pub id: String,
    pub latest: bool,
    /// A delete marker hides the object without removing its older versions.
    pub delete_marker: bool,
    pub size: u64,
    pub modified: i64,
}

/// A multipart upload that was started and never finished or aborted: its parts are billed.
#[derive(Clone)]
pub struct Upload {
    pub key: String,
    pub id: String,
    pub initiated: i64,
}

/// Changes to apply while copying an object onto itself or elsewhere; `None` keeps the source's value.
#[derive(Clone, Default)]
pub struct Edit {
    pub storage_class: Option<String>,
    pub content_type: Option<String>,
    pub cache_control: Option<String>,
    pub metadata: Option<HashMap<String, String>>,
}

/// Storage classes a user can choose, cheapest retrieval first.
pub const STORAGE_CLASSES: [&str; 7] =
    ["STANDARD", "INTELLIGENT_TIERING", "STANDARD_IA", "ONEZONE_IA", "GLACIER_IR", "GLACIER", "DEEP_ARCHIVE"];

/// Classes whose objects must be restored before they can be read.
pub fn is_archived(class: &str) -> bool {
    matches!(class, "GLACIER" | "DEEP_ARCHIVE")
}

/// The largest object a single CopyObject request can copy; bigger ones are copied in parts.
const COPY_MAX: u64 = 5 * 1024 * MIB;

/// `bucket/key` for the CopySource header: percent-encoded, slashes kept.
fn copy_source(bucket: &str, key: &str, version: Option<&str>) -> String {
    let mut out = format!("{bucket}/");
    for b in key.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    if let Some(v) = version {
        out.push_str(&format!("?versionId={v}"));
    }
    out
}

fn status<E>(e: &SdkError<E>) -> Option<u16> {
    e.raw_response().map(|r| r.status().as_u16())
}

#[derive(Default)]
pub enum State {
    #[default]
    Queued,
    Running,
    Done,
    Failed(String),
}

/// Shared between a transfer task and the UI, which reads it every frame.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
    pub state: Mutex<State>,
}

pub struct S3 {
    base: Client,
    conf: SdkConfig,
    path_style: bool,
    /// Bucket name -> client for that bucket's region.
    regional: Mutex<HashMap<String, Client>>,
}

fn es<E>(e: SdkError<E>) -> String
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
{
    match e.code() {
        Some(code) => format!("{code}: {}", e.message().unwrap_or_default()),
        None => chain(&e),
    }
}

/// An error and everything that caused it, on one line.
fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

/// How an error starts when an SSO account's sign-in token no longer works: the app then signs in again.
pub const SSO_EXPIRED: &str = "SSO sign-in is missing or has expired";

/// Credentials for an SSO account: trades the sign-in token for short-lived role keys,
/// again whenever the SDK finds them expired.
fn sso_provider(acct: &Account, token: String) -> impl ProvideCredentials + 'static {
    let (region, account_id, role) = (acct.sso_region.clone(), acct.sso_account_id.clone(), acct.sso_role_name.clone());
    provide_credentials_fn(move || {
        let (region, account_id, role, token) = (region.clone(), account_id.clone(), role.clone(), token.clone());
        async move {
            let conf = aws_sdk_sso::Config::builder().behavior_version(BehaviorVersion::latest()).region(Region::new(region)).build();
            let request =
                aws_sdk_sso::Client::from_conf(conf).get_role_credentials().account_id(account_id).role_name(role).access_token(token);
            let out = request
                .send()
                .await
                .map_err(|e| CredentialsError::provider_error(format!("{SSO_EXPIRED}, use \"SSO sign in\" ({})", es(e))))?;
            let role = out.role_credentials().ok_or_else(|| CredentialsError::provider_error("SSO returned no credentials"))?;
            let expiry = UNIX_EPOCH + Duration::from_millis(role.expiration().max(0) as u64);
            Ok(Credentials::new(
                role.access_key_id().unwrap_or_default(),
                role.secret_access_key().unwrap_or_default(),
                role.session_token().map(str::to_owned),
                Some(expiry),
                "sso",
            ))
        }
    })
}

/// IAM Identity Center device sign-in. `show` receives the page the user must approve and
/// the code it displays; the result is the access token for `sso_provider`.
pub async fn sso_login(start_url: &str, region: &str, show: impl FnOnce(String, String)) -> R<String> {
    let conf =
        aws_sdk_ssooidc::Config::builder().behavior_version(BehaviorVersion::latest()).region(Region::new(region.to_owned())).build();
    let oidc = aws_sdk_ssooidc::Client::from_conf(conf);
    let client = oidc.register_client().client_name("S3 File Manager").client_type("public").send().await.map_err(es)?;
    let (id, secret) = (client.client_id().unwrap_or_default(), client.client_secret().unwrap_or_default());
    // People paste the portal address as shown in the browser, e.g. ".../start/#/".
    let start_url = start_url.trim().trim_end_matches(['/', '#']);
    let auth = oidc.start_device_authorization().client_id(id).client_secret(secret).start_url(start_url).send().await.map_err(es)?;
    let device = auth.device_code().unwrap_or_default();
    show(auth.verification_uri_complete().unwrap_or_default().to_owned(), auth.user_code().unwrap_or_default().to_owned());
    let mut wait = Duration::from_secs(auth.interval().max(1) as u64);
    let deadline = Instant::now() + Duration::from_secs(auth.expires_in().max(0) as u64);
    while Instant::now() < deadline {
        tokio::time::sleep(wait).await;
        let poll = oidc
            .create_token()
            .client_id(id)
            .client_secret(secret)
            .grant_type("urn:ietf:params:oauth:grant-type:device_code")
            .device_code(device);
        match poll.send().await {
            Ok(token) => return token.access_token().map(str::to_owned).ok_or("no access token returned".into()),
            Err(e) => match e.as_service_error() {
                Some(s) if s.is_authorization_pending_exception() => {}
                Some(s) if s.is_slow_down_exception() => wait += Duration::from_secs(5),
                _ => return Err(es(e)),
            },
        }
    }
    Err("the sign-in was not approved in time".into())
}

pub(crate) fn io(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Multipart part size: 16 MiB, growing only when needed to stay under S3's 10,000-part limit.
pub fn part_size(len: u64) -> u64 {
    PART_MIN.max(len.div_ceil(10_000))
}

/// Maps an object key (untrusted input) to a path under `root`.
/// `None` if any component could escape `root` or is not a plain name.
pub fn local_path(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for part in rel.split('/') {
        // Windows trims trailing dots and spaces, so "..", ". ." and friends are all rejected.
        if part.trim_end_matches(['.', ' ']).is_empty() || part.contains(['\\', ':']) {
            return None;
        }
        path.push(part);
    }
    Some(path)
}

pub fn human(n: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{n} B") } else { format!("{v:.1} {}", units[u]) }
}

impl S3 {
    pub async fn connect(acct: Account, secret: Option<String>) -> S3 {
        let mut loader = aws_config::defaults(BehaviorVersion::latest());
        let secret = secret.unwrap_or_default();
        match acct.auth {
            Auth::Keys => {
                loader = loader.credentials_provider(Credentials::new(&acct.access_key, secret, None, None, "keys"));
            }
            Auth::Sso => loader = loader.credentials_provider(sso_provider(&acct, secret)),
            Auth::Profile if !acct.profile.is_empty() => loader = loader.profile_name(&acct.profile),
            Auth::Profile => {}
        }
        // Only a profile account may inherit its region from this machine's AWS config.
        let region = if acct.region.is_empty() && acct.auth != Auth::Profile { "us-east-1" } else { &acct.region };
        if !region.is_empty() {
            loader = loader.region(Region::new(region.to_owned()));
        }
        if !acct.endpoint.is_empty() {
            loader = loader.endpoint_url(&acct.endpoint);
        }
        let mut conf = loader.load().await;
        if conf.region().is_none() {
            conf = conf.into_builder().region(Region::new("us-east-1")).build();
        }
        S3 { base: Self::client(&conf, acct.path_style), conf, path_style: acct.path_style, regional: Mutex::default() }
    }

    fn client(conf: &SdkConfig, path_style: bool) -> Client {
        let mut b = aws_sdk_s3::config::Builder::from(conf).force_path_style(path_style);
        if conf.endpoint_url().is_some() {
            // Many S3-compatible servers reject the SDK's default checksum trailers.
            b = b
                .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
                .response_checksum_validation(ResponseChecksumValidation::WhenRequired);
        }
        Client::from_conf(b.build())
    }

    /// On AWS a bucket must be addressed in its own region, so find it once and cache a client.
    async fn for_bucket(&self, bucket: &str) -> Client {
        if self.conf.endpoint_url().is_some() {
            return self.base.clone();
        }
        if let Some(c) = self.regional.lock().unwrap().get(bucket) {
            return c.clone();
        }
        // HeadBucket reports the real region even when it answers with a redirect or 403.
        let region = match self.base.head_bucket().bucket(bucket).send().await {
            Ok(o) => o.bucket_region().map(str::to_owned),
            Err(e) => e.raw_response().and_then(|r| r.headers().get("x-amz-bucket-region")).map(str::to_owned),
        };
        let client = match region {
            Some(r) if Some(r.as_str()) != self.conf.region().map(|x| x.as_ref()) => {
                let conf = self.conf.clone().into_builder().region(Region::new(r)).build();
                Self::client(&conf, self.path_style)
            }
            _ => self.base.clone(),
        };
        self.regional.lock().unwrap().insert(bucket.to_owned(), client.clone());
        client
    }

    pub async fn buckets(&self) -> R<Vec<String>> {
        let out = self.base.list_buckets().send().await.map_err(es)?;
        Ok(out.buckets().iter().filter_map(|b| b.name().map(str::to_owned)).collect())
    }

    pub async fn create_bucket(&self, name: &str) -> R<()> {
        let region = self.conf.region().map(|r| r.to_string()).unwrap_or_default();
        let mut req = self.base.create_bucket().bucket(name);
        if region != "us-east-1" && self.conf.endpoint_url().is_none() {
            let constraint = BucketLocationConstraint::from(region.as_str());
            req = req.create_bucket_configuration(CreateBucketConfiguration::builder().location_constraint(constraint).build());
        }
        req.send().await.map_err(es)?;
        Ok(())
    }

    pub async fn delete_bucket(&self, name: &str) -> R<()> {
        self.for_bucket(name).await.delete_bucket().bucket(name).send().await.map_err(es)?;
        Ok(())
    }

    /// One page of up to 1000 entries. `folders` groups keys by "/" (the folder view);
    /// without it the listing is flat and recursive.
    pub async fn list_page(&self, bucket: &str, prefix: &str, folders: bool, token: Option<String>) -> R<(Vec<Entry>, Option<String>)> {
        let client = self.for_bucket(bucket).await;
        let mut req = client.list_objects_v2().bucket(bucket).prefix(prefix).set_continuation_token(token);
        if folders {
            req = req.delimiter("/");
        }
        let out = req.send().await.map_err(es)?;
        let mut entries: Vec<Entry> = out
            .common_prefixes()
            .iter()
            .filter_map(|p| p.prefix())
            .map(|p| Entry { key: p.to_owned(), is_dir: true, ..Default::default() })
            .collect();
        entries.extend(out.contents().iter().filter_map(|o| {
            let key = o.key()?;
            // In the folder view, hide the zero-byte marker object for the folder itself.
            (!folders || key != prefix).then(|| Entry {
                key: key.to_owned(),
                is_dir: false,
                size: o.size().unwrap_or(0).max(0) as u64,
                modified: o.last_modified().map(|d| d.secs()).unwrap_or(0),
                class: o.storage_class().map(|s| s.as_str().to_owned()).unwrap_or_default(),
            })
        }));
        Ok((entries, out.next_continuation_token().map(str::to_owned)))
    }

    /// Every object under `prefix`, recursively.
    pub async fn list_all(&self, bucket: &str, prefix: &str) -> R<Vec<Entry>> {
        let (mut all, mut token) = (Vec::new(), None);
        loop {
            let (page, next) = self.list_page(bucket, prefix, false, token).await?;
            all.extend(page);
            match next {
                Some(t) => token = Some(t),
                None => return Ok(all),
            }
        }
    }

    pub async fn upload(&self, bucket: &str, key: &str, path: &Path, p: &Progress) -> R<()> {
        let client = self.for_bucket(bucket).await;
        let len = tokio::fs::metadata(path).await.map_err(io)?.len();
        p.total.store(len, Relaxed);
        if len <= PART_MIN {
            let body = ByteStream::from_path(path).await.map_err(io)?;
            client.put_object().bucket(bucket).key(key).body(body).send().await.map_err(es)?;
            p.done.store(len, Relaxed);
            return Ok(());
        }
        let created = client.create_multipart_upload().bucket(bucket).key(key).send().await.map_err(es)?;
        let id = created.upload_id().ok_or("server returned no upload id")?.to_owned();
        let result = Self::upload_parts(&client, bucket, key, path, len, &id, p).await;
        if result.is_err() {
            // Abandoned parts are billed until aborted, so always clean up.
            let _ = client.abort_multipart_upload().bucket(bucket).key(key).upload_id(&id).send().await;
        }
        result
    }

    // ponytail: parts go up one at a time; upload them concurrently if single large files are too slow.
    async fn upload_parts(client: &Client, bucket: &str, key: &str, path: &Path, len: u64, id: &str, p: &Progress) -> R<()> {
        let size = part_size(len);
        let (mut parts, mut offset) = (Vec::new(), 0);
        while offset < len {
            if p.cancel.load(Relaxed) {
                return Err("cancelled".into());
            }
            let n = size.min(len - offset);
            let body = ByteStream::read_from().path(path).offset(offset).length(Length::Exact(n)).build().await.map_err(io)?;
            let number = parts.len() as i32 + 1;
            let out = client.upload_part().bucket(bucket).key(key).upload_id(id).part_number(number).body(body).send().await.map_err(es)?;
            parts.push(CompletedPart::builder().part_number(number).set_e_tag(out.e_tag().map(str::to_owned)).build());
            offset += n;
            p.done.store(offset, Relaxed);
        }
        let done = CompletedMultipartUpload::builder().set_parts(Some(parts)).build();
        client.complete_multipart_upload().bucket(bucket).key(key).upload_id(id).multipart_upload(done).send().await.map_err(es)?;
        Ok(())
    }

    /// Downloads the object, or one `version` of it.
    pub async fn download(&self, bucket: &str, key: &str, version: Option<&str>, dest: &Path, p: &Progress) -> R<()> {
        // Never overwrite a local file without being asked to.
        if dest.exists() {
            return Err("already exists locally, skipped".into());
        }
        let client = self.for_bucket(bucket).await;
        let out = client.get_object().bucket(bucket).key(key).set_version_id(version.map(str::to_owned)).send().await.map_err(es)?;
        p.total.store(out.content_length().unwrap_or(0).max(0) as u64, Relaxed);
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir).await.map_err(io)?;
        }
        // Stream to a temporary name so a failed download never looks like a complete file.
        let part = PathBuf::from(format!("{}.part", dest.display()));
        let result = Self::stream_to(out.body, &part, p).await;
        match result {
            Ok(()) => tokio::fs::rename(&part, dest).await.map_err(io),
            Err(e) => {
                let _ = tokio::fs::remove_file(&part).await;
                Err(e)
            }
        }
    }

    async fn stream_to(mut body: ByteStream, part: &Path, p: &Progress) -> R<()> {
        let mut file = tokio::fs::File::create(part).await.map_err(io)?;
        while let Some(chunk) = body.try_next().await.map_err(io)? {
            if p.cancel.load(Relaxed) {
                return Err("cancelled".into());
            }
            file.write_all(&chunk).await.map_err(io)?;
            p.done.fetch_add(chunk.len() as u64, Relaxed);
        }
        file.flush().await.map_err(io)
    }

    pub async fn delete(&self, bucket: &str, keys: Vec<String>) -> R<()> {
        let client = self.for_bucket(bucket).await;
        for chunk in keys.chunks(1000) {
            let ids = chunk.iter().map(|k| ObjectIdentifier::builder().key(k).build().map_err(io)).collect::<R<Vec<_>>>()?;
            let delete = Delete::builder().set_objects(Some(ids)).quiet(true).build().map_err(io)?;
            let out = client.delete_objects().bucket(bucket).delete(delete).send().await.map_err(es)?;
            if let Some(e) = out.errors().first() {
                return Err(format!("{}: {}", e.key().unwrap_or_default(), e.message().unwrap_or_default()));
            }
        }
        Ok(())
    }

    /// Creates the zero-byte marker object that S3 tools show as an empty folder.
    pub async fn make_folder(&self, bucket: &str, key: &str) -> R<()> {
        let client = self.for_bucket(bucket).await;
        client.put_object().bucket(bucket).key(key).body(ByteStream::from_static(b"")).send().await.map_err(es)?;
        Ok(())
    }

    /// A presigned GET link. SigV4 caps the lifetime at 7 days.
    pub async fn url(&self, bucket: &str, key: &str, secs: u64) -> R<String> {
        let config = PresigningConfig::expires_in(Duration::from_secs(secs)).map_err(io)?;
        let client = self.for_bucket(bucket).await;
        let req = client.get_object().bucket(bucket).key(key).presigned(config).await.map_err(es)?;
        Ok(req.uri().to_owned())
    }

    pub async fn props(&self, bucket: &str, key: &str) -> R<Vec<(String, String)>> {
        let client = self.for_bucket(bucket).await;
        let o = client.head_object().bucket(bucket).key(key).send().await.map_err(es)?;
        let mut rows = vec![("Key".to_owned(), key.to_owned()), ("Size".to_owned(), format!("{} bytes", o.content_length().unwrap_or(0)))];
        let optional = [
            ("Content-Type", o.content_type().map(str::to_owned)),
            ("ETag", o.e_tag().map(str::to_owned)),
            ("Last modified", o.last_modified().and_then(|d| d.fmt(DateTimeFormat::DateTime).ok())),
            ("Storage class", o.storage_class().map(|s| s.as_str().to_owned())),
            ("Encryption", o.server_side_encryption().map(|s| s.as_str().to_owned())),
            ("Version ID", o.version_id().map(str::to_owned)),
            ("Cache-Control", o.cache_control().map(str::to_owned)),
            // `ongoing-request="false", expiry-date=...` once an archived object is readable again.
            ("Restore", o.restore().map(str::to_owned)),
        ];
        rows.extend(optional.into_iter().filter_map(|(k, v)| Some((k.to_owned(), v?))));
        for (k, v) in o.metadata().into_iter().flatten() {
            rows.push((format!("x-amz-meta-{k}"), v.clone()));
        }
        Ok(rows)
    }

    /// Copies an object, applying `edit` if given. Copying onto itself needs an `edit`.
    /// Refuses to replace an existing object at the destination unless `overwrite`.
    // ponytail: object tags are kept by single-request copies but dropped by copies in parts (over 5 GiB).
    pub async fn copy(
        &self,
        (from_bucket, from_key, version): (&str, &str, Option<&str>),
        (to_bucket, to_key): (&str, &str),
        edit: Option<&Edit>,
        overwrite: bool,
        p: &Progress,
    ) -> R<()> {
        let from = self.for_bucket(from_bucket).await;
        let head =
            from.head_object().bucket(from_bucket).key(from_key).set_version_id(version.map(str::to_owned)).send().await.map_err(es)?;
        let to = self.for_bucket(to_bucket).await;
        if !overwrite && to.head_object().bucket(to_bucket).key(to_key).send().await.is_ok() {
            return Err("already exists there, skipped".into());
        }
        let len = head.content_length().unwrap_or(0).max(0) as u64;
        p.total.store(len, Relaxed);
        let edit = edit.cloned().unwrap_or_default();
        // A plain copy is also written in the default class unless told otherwise, so keep the source's.
        let class = edit.storage_class.clone().or_else(|| head.storage_class().map(|c| c.as_str().to_owned()));
        let class = class.map(|c| StorageClass::from(c.as_str()));
        let replace = edit.content_type.is_some() || edit.cache_control.is_some() || edit.metadata.is_some();
        let content_type = edit.content_type.clone().or_else(|| head.content_type().map(str::to_owned));
        let cache_control = edit.cache_control.clone().or_else(|| head.cache_control().map(str::to_owned));
        let metadata = edit.metadata.clone().or_else(|| head.metadata().cloned());
        let source = copy_source(from_bucket, from_key, version);
        if len <= COPY_MAX {
            let mut req = to.copy_object().bucket(to_bucket).key(to_key).copy_source(source).set_storage_class(class);
            if replace || (from_bucket, from_key) == (to_bucket, to_key) {
                req = req
                    .metadata_directive(MetadataDirective::Replace)
                    .set_content_type(content_type)
                    .set_cache_control(cache_control)
                    .set_content_disposition(head.content_disposition().map(str::to_owned))
                    .set_content_encoding(head.content_encoding().map(str::to_owned))
                    .set_content_language(head.content_language().map(str::to_owned))
                    .set_metadata(metadata);
            }
            req.send().await.map_err(es)?;
            p.done.store(len, Relaxed);
            return Ok(());
        }
        let created = to
            .create_multipart_upload()
            .bucket(to_bucket)
            .key(to_key)
            .set_storage_class(class)
            .set_content_type(content_type)
            .set_cache_control(cache_control)
            .set_content_disposition(head.content_disposition().map(str::to_owned))
            .set_content_encoding(head.content_encoding().map(str::to_owned))
            .set_metadata(metadata)
            .send()
            .await
            .map_err(es)?;
        let id = created.upload_id().ok_or("server returned no upload id")?.to_owned();
        let result = async {
            let size = part_size(len);
            let (mut parts, mut offset) = (Vec::new(), 0);
            while offset < len {
                if p.cancel.load(Relaxed) {
                    return Err("cancelled".to_owned());
                }
                let n = size.min(len - offset);
                let number = parts.len() as i32 + 1;
                let out = to
                    .upload_part_copy()
                    .bucket(to_bucket)
                    .key(to_key)
                    .upload_id(&id)
                    .part_number(number)
                    .copy_source(&source)
                    .copy_source_range(format!("bytes={offset}-{}", offset + n - 1))
                    .send()
                    .await
                    .map_err(es)?;
                let etag = out.copy_part_result().and_then(|r| r.e_tag()).map(str::to_owned);
                parts.push(CompletedPart::builder().part_number(number).set_e_tag(etag).build());
                offset += n;
                p.done.store(offset, Relaxed);
            }
            let done = CompletedMultipartUpload::builder().set_parts(Some(parts)).build();
            let complete = to.complete_multipart_upload().bucket(to_bucket).key(to_key).upload_id(&id).multipart_upload(done);
            complete.send().await.map_err(es).map(drop)
        }
        .await;
        if result.is_err() {
            let _ = to.abort_multipart_upload().bucket(to_bucket).key(to_key).upload_id(&id).send().await;
        }
        result
    }

    /// Size and modified time (seconds since 1970) of an object, or `None` when there is none at `key`.
    pub async fn stat(&self, bucket: &str, key: &str) -> R<Option<(u64, i64)>> {
        let client = self.for_bucket(bucket).await;
        match client.head_object().bucket(bucket).key(key).send().await {
            Ok(o) => Ok(Some((o.content_length().unwrap_or(0).max(0) as u64, o.last_modified().map(|d| d.secs()).unwrap_or(0)))),
            Err(e) if status(&e) == Some(404) => Ok(None),
            Err(e) => Err(es(e)),
        }
    }

    /// Whether anything is stored under `prefix` (a folder exists as long as something is in it, or its marker is).
    pub async fn has_prefix(&self, bucket: &str, prefix: &str) -> R<bool> {
        let client = self.for_bucket(bucket).await;
        let out = client.list_objects_v2().bucket(bucket).prefix(prefix).max_keys(1).send().await.map_err(es)?;
        Ok(out.key_count().unwrap_or(0) > 0)
    }

    /// The object's bytes from `from` to the end, as a stream.
    pub async fn stream(&self, bucket: &str, key: &str, from: u64) -> R<ByteStream> {
        let client = self.for_bucket(bucket).await;
        let range = (from > 0).then(|| format!("bytes={from}-"));
        let out = client.get_object().bucket(bucket).key(key).set_range(range).send().await.map_err(es)?;
        Ok(out.body)
    }

    /// An object's current class, content type, caching and metadata, as an `Edit` that would change nothing.
    pub async fn edit_of(&self, bucket: &str, key: &str) -> R<Edit> {
        let client = self.for_bucket(bucket).await;
        let o = client.head_object().bucket(bucket).key(key).send().await.map_err(es)?;
        Ok(Edit {
            storage_class: Some(o.storage_class().map_or("STANDARD", |c| c.as_str()).to_owned()),
            content_type: o.content_type().map(str::to_owned),
            cache_control: o.cache_control().map(str::to_owned),
            metadata: Some(o.metadata().cloned().unwrap_or_default()),
        })
    }

    /// Asks S3 to make an archived object readable for `days`. `tier` is Expedited, Standard or Bulk.
    pub async fn restore(&self, bucket: &str, key: &str, days: i32, tier: &str) -> R<()> {
        let job = GlacierJobParameters::builder().tier(Tier::from(tier)).build().map_err(io)?;
        let request = RestoreRequest::builder().days(days).glacier_job_parameters(job).build();
        let client = self.for_bucket(bucket).await;
        let sent = client.restore_object().bucket(bucket).key(key).restore_request(request).send().await;
        match sent {
            Ok(_) => Ok(()),
            // Already being restored: nothing more to ask for.
            Err(e) if status(&e) == Some(409) => Ok(()),
            Err(e) => Err(es(e)),
        }
    }

    /// Every version of `key`, newest first.
    pub async fn versions(&self, bucket: &str, key: &str) -> R<Vec<Version>> {
        let client = self.for_bucket(bucket).await;
        let (mut all, mut marker, mut id_marker) = (Vec::new(), None, None);
        loop {
            let req = client.list_object_versions().bucket(bucket).prefix(key).set_key_marker(marker).set_version_id_marker(id_marker);
            let out = req.send().await.map_err(es)?;
            for v in out.versions().iter().filter(|v| v.key() == Some(key)) {
                all.push(Version {
                    id: v.version_id().unwrap_or("null").to_owned(),
                    latest: v.is_latest().unwrap_or(false),
                    delete_marker: false,
                    size: v.size().unwrap_or(0).max(0) as u64,
                    modified: v.last_modified().map(|d| d.secs()).unwrap_or(0),
                });
            }
            for m in out.delete_markers().iter().filter(|m| m.key() == Some(key)) {
                all.push(Version {
                    id: m.version_id().unwrap_or("null").to_owned(),
                    latest: m.is_latest().unwrap_or(false),
                    delete_marker: true,
                    size: 0,
                    modified: m.last_modified().map(|d| d.secs()).unwrap_or(0),
                });
            }
            if !out.is_truncated().unwrap_or(false) {
                break;
            }
            (marker, id_marker) = (out.next_key_marker().map(str::to_owned), out.next_version_id_marker().map(str::to_owned));
        }
        all.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.latest.cmp(&a.latest)));
        Ok(all)
    }

    /// Permanently deletes one version: unlike a plain delete, this cannot be undone.
    pub async fn delete_version(&self, bucket: &str, key: &str, version: &str) -> R<()> {
        let client = self.for_bucket(bucket).await;
        client.delete_object().bucket(bucket).key(key).version_id(version).send().await.map_err(es)?;
        Ok(())
    }

    /// Object count and total size under `prefix` (the whole bucket for ""), with a line per storage class.
    // ponytail: lists every object, so huge buckets take a while; S3 Storage Lens or CloudWatch metrics are faster there.
    pub async fn size(&self, bucket: &str, prefix: &str) -> R<Vec<(String, String)>> {
        let objects = self.list_all(bucket, prefix).await?;
        let mut by_class: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
        for o in &objects {
            let class = if o.class.is_empty() { "STANDARD" } else { &o.class };
            let entry = by_class.entry(class.to_owned()).or_default();
            *entry = (entry.0 + 1, entry.1 + o.size);
        }
        let total: u64 = objects.iter().map(|o| o.size).sum();
        let mut rows = vec![
            ("Location".to_owned(), format!("{bucket}/{prefix}")),
            ("Objects".to_owned(), objects.len().to_string()),
            ("Total size".to_owned(), format!("{} ({total} bytes)", human(total))),
        ];
        for (class, (count, size)) in by_class {
            rows.push((format!("  {class}"), format!("{count} objects, {}", human(size))));
        }
        Ok(rows)
    }

    /// Multipart uploads in `bucket` that were never completed or aborted.
    pub async fn uploads(&self, bucket: &str) -> R<Vec<Upload>> {
        let client = self.for_bucket(bucket).await;
        let (mut all, mut marker, mut id_marker) = (Vec::new(), None, None);
        loop {
            let req = client.list_multipart_uploads().bucket(bucket).set_key_marker(marker).set_upload_id_marker(id_marker);
            let out = req.send().await.map_err(es)?;
            all.extend(out.uploads().iter().map(|u| Upload {
                key: u.key().unwrap_or_default().to_owned(),
                id: u.upload_id().unwrap_or_default().to_owned(),
                initiated: u.initiated().map(|d| d.secs()).unwrap_or(0),
            }));
            if !out.is_truncated().unwrap_or(false) {
                return Ok(all);
            }
            (marker, id_marker) = (out.next_key_marker().map(str::to_owned), out.next_upload_id_marker().map(str::to_owned));
        }
    }

    pub async fn abort_upload(&self, bucket: &str, key: &str, id: &str) -> R<()> {
        let client = self.for_bucket(bucket).await;
        client.abort_multipart_upload().bucket(bucket).key(key).upload_id(id).send().await.map_err(es)?;
        Ok(())
    }

    /// A presigned PUT: whoever has the link can upload (and replace) this one key until it expires.
    pub async fn upload_url(&self, bucket: &str, key: &str, secs: u64) -> R<String> {
        let config = PresigningConfig::expires_in(Duration::from_secs(secs)).map_err(io)?;
        let client = self.for_bucket(bucket).await;
        let req = client.put_object().bucket(bucket).key(key).presigned(config).await.map_err(es)?;
        Ok(req.uri().to_owned())
    }

    /// Makes the object readable by anyone (`public`), or by its owner only.
    /// Fails on buckets with ACLs disabled or public access blocked, which is the S3 default.
    pub async fn set_public(&self, bucket: &str, key: &str, public: bool) -> R<()> {
        let acl = if public { ObjectCannedAcl::PublicRead } else { ObjectCannedAcl::Private };
        let client = self.for_bucket(bucket).await;
        client.put_object_acl().bucket(bucket).key(key).acl(acl).send().await.map_err(es)?;
        Ok(())
    }

    /// The plain (unsigned) address of an object: it works only if the object is public.
    pub async fn public_url(&self, bucket: &str, key: &str) -> String {
        let encoded = copy_source("", key, None);
        let key = encoded.trim_start_matches('/');
        if let Some(endpoint) = self.conf.endpoint_url() {
            return format!("{}/{bucket}/{key}", endpoint.trim_end_matches('/'));
        }
        let client = self.for_bucket(bucket).await;
        let region = client.config().region().map(|r| r.to_string()).unwrap_or_else(|| "us-east-1".into());
        format!("https://{bucket}.s3.{region}.amazonaws.com/{key}")
    }

    /// The first `max` bytes of an object, and its full size.
    pub async fn read(&self, bucket: &str, key: &str, max: u64) -> R<(Vec<u8>, u64)> {
        let client = self.for_bucket(bucket).await;
        let out = client.get_object().bucket(bucket).key(key).range(format!("bytes=0-{}", max.max(1) - 1)).send().await.map_err(es)?;
        // "bytes 0-99/1234": the total is after the slash.
        let total = out.content_range().and_then(|r| r.rsplit('/').next()?.parse().ok());
        let total = total.unwrap_or(out.content_length().unwrap_or(0).max(0) as u64);
        let bytes = out.body.collect().await.map_err(io)?.into_bytes().to_vec();
        Ok((bytes, total))
    }

    /// Settings of a bucket, as (section, value) rows. Settings that are not configured say so;
    /// ones the account may not read say that instead of failing the whole report.
    pub async fn bucket_details(&self, bucket: &str) -> R<Vec<(String, String)>> {
        fn or_reason<T, E: ProvideErrorMetadata + std::error::Error + 'static>(
            result: Result<T, SdkError<E>>,
            show: impl FnOnce(T) -> String,
        ) -> String {
            match result {
                Ok(value) => show(value),
                Err(e) if status(&e) == Some(404) => "Not configured".into(),
                Err(e) if status(&e) == Some(403) => "No permission to read this".into(),
                Err(e) => es(e),
            }
        }
        let client = self.for_bucket(bucket).await;
        let region = client.config().region().map(|r| r.to_string()).unwrap_or_default();
        let mut rows = vec![("Name".to_owned(), bucket.to_owned()), ("Region".to_owned(), region)];
        let versioning = client.get_bucket_versioning().bucket(bucket).send().await;
        rows.push(("Versioning".into(), or_reason(versioning, |v| v.status().map_or("Never enabled".into(), |s| s.as_str().to_owned()))));
        let encryption = client.get_bucket_encryption().bucket(bucket).send().await;
        rows.push((
            "Default encryption".into(),
            or_reason(encryption, |e| {
                let rule = e.server_side_encryption_configuration().and_then(|c| c.rules().first().cloned());
                let default = rule.as_ref().and_then(|r| r.apply_server_side_encryption_by_default().cloned());
                match default {
                    Some(d) => match d.kms_master_key_id() {
                        Some(key) => format!("{} ({key})", d.sse_algorithm().as_str()),
                        None => d.sse_algorithm().as_str().to_owned(),
                    },
                    None => "None".into(),
                }
            }),
        ));
        let block = client.get_public_access_block().bucket(bucket).send().await;
        rows.push((
            "Public access".into(),
            or_reason(block, |b| match b.public_access_block_configuration() {
                Some(c) if c.block_public_acls() == Some(true) && c.block_public_policy() == Some(true) => "Blocked".into(),
                Some(c) => format!(
                    "Partly blocked (ACLs {}, policies {})",
                    if c.block_public_acls() == Some(true) { "blocked" } else { "allowed" },
                    if c.block_public_policy() == Some(true) { "blocked" } else { "allowed" }
                ),
                None => "Not blocked".into(),
            }),
        ));
        let ownership = client.get_bucket_ownership_controls().bucket(bucket).send().await;
        rows.push((
            "Object ownership".into(),
            or_reason(ownership, |o| {
                let rule = o.ownership_controls().and_then(|c| c.rules().first().map(|r| r.object_ownership().as_str().to_owned()));
                rule.map_or(
                    "Not set".into(),
                    |r| if r == "BucketOwnerEnforced" { "ACLs disabled (bucket owner enforced)".into() } else { r },
                )
            }),
        ));
        let lifecycle = client.get_bucket_lifecycle_configuration().bucket(bucket).send().await;
        match lifecycle {
            Ok(l) if !l.rules().is_empty() => {
                for rule in l.rules() {
                    let mut parts = vec![rule.status().as_str().to_owned()];
                    for t in rule.transitions() {
                        let class = t.storage_class().map(|c| c.as_str()).unwrap_or("?");
                        parts.push(format!("to {class} after {} days", t.days().unwrap_or(0)));
                    }
                    if let Some(days) = rule.expiration().and_then(|e| e.days()) {
                        parts.push(format!("delete after {days} days"));
                    }
                    if let Some(days) = rule.abort_incomplete_multipart_upload().and_then(|a| a.days_after_initiation()) {
                        parts.push(format!("abort incomplete uploads after {days} days"));
                    }
                    rows.push((format!("Lifecycle: {}", rule.id().unwrap_or("rule")), parts.join(", ")));
                }
            }
            other => rows.push(("Lifecycle".into(), or_reason(other, |_| "No rules".into()))),
        }
        let tags = client.get_bucket_tagging().bucket(bucket).send().await;
        rows.push((
            "Tags".into(),
            or_reason(tags, |t| t.tag_set().iter().map(|t| format!("{}={}", t.key(), t.value())).collect::<Vec<_>>().join(", ")),
        ));
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_size_stays_within_s3_limits() {
        assert_eq!(part_size(100 * MIB), 16 * MIB);
        // 5 TiB is the largest object S3 accepts: it must still fit in 10,000 parts.
        let max = 5 * 1024 * 1024 * MIB;
        assert!(max.div_ceil(part_size(max)) <= 10_000);
        assert!(part_size(max) <= 5 * 1024 * MIB);
    }

    #[test]
    fn local_path_cannot_escape_root() {
        let root = Path::new("root");
        assert_eq!(local_path(root, "a/b.txt"), Some(root.join("a").join("b.txt")));
        for bad in ["../x", "a/../../x", "a//b", "/etc/passwd", "a/./b", "a/.. /b", "C:/x", "a\\..\\b", "a/..."] {
            assert_eq!(local_path(root, bad), None, "{bad}");
        }
    }

    /// End-to-end check against a throwaway S3-compatible server (it creates and deletes a bucket):
    /// set S3PANE_TEST_ENDPOINT, S3PANE_TEST_KEY and S3PANE_TEST_SECRET, then `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn round_trip_against_live_endpoint() {
        let env = |name: &str| std::env::var(name).expect(name);
        let acct = Account {
            auth: Auth::Keys,
            access_key: env("S3PANE_TEST_KEY"),
            endpoint: env("S3PANE_TEST_ENDPOINT"),
            path_style: true,
            ..Default::default()
        };
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let s3 = S3::connect(acct, Some(env("S3PANE_TEST_SECRET"))).await;
            let bucket = "s3pane-roundtrip";
            s3.create_bucket(bucket).await.unwrap();
            assert!(s3.buckets().await.unwrap().contains(&bucket.to_owned()));
            let dir = std::env::temp_dir().join(format!("s3pane-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();

            // One file small enough for a single PUT, one that needs three multipart parts.
            for (name, len) in [("small.bin", 1000), ("big.bin", (PART_MIN * 2 + 12_345) as usize)] {
                let data: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
                let (local, key) = (dir.join(name), format!("dir/{name}"));
                std::fs::write(&local, &data).unwrap();
                let progress = Progress::default();
                s3.upload(bucket, &key, &local, &progress).await.unwrap();
                assert_eq!(progress.done.load(Relaxed), len as u64);

                let back = dir.join(format!("back-{name}"));
                let cancelled = Progress::default();
                cancelled.cancel.store(true, Relaxed);
                assert_eq!(s3.download(bucket, &key, None, &back, &cancelled).await, Err("cancelled".into()));
                assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "a cancelled download leaves nothing behind");
                s3.download(bucket, &key, None, &back, &Progress::default()).await.unwrap();
                assert_eq!(std::fs::read(&back).unwrap(), data);
                assert!(s3.download(bucket, &key, None, &back, &Progress::default()).await.is_err(), "never overwrites");
                std::fs::remove_file(&back).unwrap();
                std::fs::remove_file(&local).unwrap();
            }

            s3.make_folder(bucket, "empty/").await.unwrap();
            let (top, _) = s3.list_page(bucket, "", true, None).await.unwrap();
            let seen: Vec<_> = top.iter().map(|e| (e.key.as_str(), e.is_dir)).collect();
            assert_eq!(seen, [("dir/", true), ("empty/", true)]);
            let (inside, _) = s3.list_page(bucket, "empty/", true, None).await.unwrap();
            assert!(inside.is_empty(), "the folder's own marker object is hidden");
            let props = s3.props(bucket, "dir/small.bin").await.unwrap();
            assert!(props.contains(&("Size".to_owned(), "1000 bytes".to_owned())));
            let url = s3.url(bucket, "dir/small.bin", 60).await.unwrap();
            assert!(url.contains("X-Amz-Signature"));
            println!("PRESIGNED {url}");

            let keys: Vec<String> = s3.list_all(bucket, "").await.unwrap().into_iter().map(|e| e.key).collect();
            assert_eq!(keys.len(), 3);
            s3.delete(bucket, keys).await.unwrap();
            assert!(s3.list_all(bucket, "").await.unwrap().is_empty());
            s3.delete_bucket(bucket).await.unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
        });
    }

    /// Copy, move, edit, versions, restore, sizes, incomplete uploads, sharing and bucket details,
    /// against a throwaway server (same variables as above; moto works): `cargo test file_ops -- --ignored`.
    #[test]
    #[ignore]
    fn file_ops_against_live_endpoint() {
        let env = |name: &str| std::env::var(name).expect(name);
        let acct = Account {
            auth: Auth::Keys,
            access_key: env("S3PANE_TEST_KEY"),
            endpoint: env("S3PANE_TEST_ENDPOINT"),
            path_style: true,
            ..Default::default()
        };
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let s3 = S3::connect(acct, Some(env("S3PANE_TEST_SECRET"))).await;
            let (a, b) = ("s3fm-ops-a", "s3fm-ops-b");
            s3.create_bucket(a).await.unwrap();
            s3.create_bucket(b).await.unwrap();
            let client = s3.for_bucket(a).await;
            let put = |key: &'static str, body: &'static [u8], class: Option<StorageClass>| {
                let req = client.put_object().bucket(a).key(key).body(ByteStream::from_static(body)).content_type("text/plain");
                req.metadata("owner", "me").set_storage_class(class).send()
            };
            put("docs/a b+c.txt", b"hello", None).await.unwrap();
            let p = Progress::default;

            // Copy across buckets keeps the content type and metadata, and never replaces silently.
            s3.copy((a, "docs/a b+c.txt", None), (b, "copied.txt"), None, false, &p()).await.unwrap();
            let head = s3.for_bucket(b).await.head_object().bucket(b).key("copied.txt").send().await.unwrap();
            assert_eq!(head.content_type(), Some("text/plain"));
            assert_eq!(head.metadata().unwrap().get("owner").map(String::as_str), Some("me"));
            let again = s3.copy((a, "docs/a b+c.txt", None), (b, "copied.txt"), None, false, &p()).await;
            assert_eq!(again, Err("already exists there, skipped".into()));

            // Editing in place replaces the metadata and class.
            let edit = Edit {
                storage_class: Some("STANDARD_IA".into()),
                content_type: Some("text/markdown".into()),
                metadata: Some(HashMap::from([("team".into(), "ops".into())])),
                ..Default::default()
            };
            s3.copy((a, "docs/a b+c.txt", None), (a, "docs/a b+c.txt"), Some(&edit), true, &p()).await.unwrap();
            let props = s3.props(a, "docs/a b+c.txt").await.unwrap();
            assert!(props.contains(&("Content-Type".into(), "text/markdown".into())), "{props:?}");
            assert!(props.contains(&("x-amz-meta-team".into(), "ops".into())), "{props:?}");
            assert!(!props.iter().any(|(k, _)| k == "x-amz-meta-owner"), "replaced, not merged");
            let (listed, _) = s3.list_page(a, "docs/", true, None).await.unwrap();
            assert_eq!(listed[0].class, "STANDARD_IA");
            assert!(listed[0].modified > 1_700_000_000, "a real timestamp");

            // Versions: two writes give two versions; the older one can be read and removed.
            client
                .put_bucket_versioning()
                .bucket(a)
                .versioning_configuration(
                    aws_sdk_s3::types::VersioningConfiguration::builder()
                        .status(aws_sdk_s3::types::BucketVersioningStatus::Enabled)
                        .build(),
                )
                .send()
                .await
                .unwrap();
            put("v.txt", b"one", None).await.unwrap();
            put("v.txt", b"two", None).await.unwrap();
            let versions = s3.versions(a, "v.txt").await.unwrap();
            assert_eq!(versions.len(), 2);
            assert!(versions[0].latest && !versions[1].latest);
            let old = versions[1].id.clone();
            s3.copy((a, "v.txt", Some(&old)), (a, "v.txt"), Some(&Edit::default()), true, &p()).await.unwrap();
            assert_eq!(s3.read(a, "v.txt", 100).await.unwrap(), (b"one".to_vec(), 3), "the old version restored on top");
            s3.delete_version(a, "v.txt", &old).await.unwrap();
            assert_eq!(s3.versions(a, "v.txt").await.unwrap().len(), 2);

            // Restore of an archived object is accepted.
            put("cold.bin", b"brr", Some(StorageClass::Glacier)).await.unwrap();
            s3.restore(a, "cold.bin", 2, "Standard").await.unwrap();

            // Partial reads report the full size.
            assert_eq!(s3.read(a, "docs/a b+c.txt", 2).await.unwrap(), (b"he".to_vec(), 5));

            let size = s3.size(a, "").await.unwrap();
            assert!(size.contains(&("Objects".into(), "3".into())), "{size:?}");

            // An abandoned multipart upload shows up and can be aborted.
            let started = client.create_multipart_upload().bucket(a).key("big.bin").send().await.unwrap();
            let uploads = s3.uploads(a).await.unwrap();
            assert_eq!(uploads.len(), 1);
            assert_eq!(uploads[0].id, started.upload_id().unwrap());
            s3.abort_upload(a, "big.bin", &uploads[0].id).await.unwrap();
            assert!(s3.uploads(a).await.unwrap().is_empty());

            assert!(s3.upload_url(a, "drop.txt", 60).await.unwrap().contains("X-Amz-Signature"));
            s3.set_public(b, "copied.txt", true).await.unwrap();
            let public = s3.public_url(a, "docs/a b+c.txt").await;
            assert!(public.ends_with("/s3fm-ops-a/docs/a%20b%2Bc.txt"), "{public}");

            let details = s3.bucket_details(a).await.unwrap();
            assert!(details.contains(&("Versioning".into(), "Enabled".into())), "{details:?}");

            // Clean up every version, then both buckets.
            for key in ["docs/a b+c.txt", "v.txt", "cold.bin"] {
                for v in s3.versions(a, key).await.unwrap() {
                    s3.delete_version(a, key, &v.id).await.unwrap();
                }
            }
            s3.delete(b, vec!["copied.txt".into()]).await.unwrap();
            s3.delete_bucket(a).await.unwrap();
            s3.delete_bucket(b).await.unwrap();
        });
    }

    #[test]
    fn copy_source_is_percent_encoded() {
        assert_eq!(copy_source("b", "a b/ü+c.txt", None), "b/a%20b/%C3%BC%2Bc.txt");
        assert_eq!(copy_source("b", "k", Some("v1")), "b/k?versionId=v1");
    }

    /// Checks the SSO device sign-in as far as it goes without a person approving it:
    /// set S3PANE_SSO_START_URL and S3PANE_SSO_REGION, then `cargo test sso -- --ignored`.
    #[test]
    #[ignore]
    fn sso_sign_in_reaches_the_approval_step() {
        let env = |name: &str| std::env::var(name).expect(name);
        let (start_url, region) = (env("S3PANE_SSO_START_URL"), env("S3PANE_SSO_REGION"));
        let (tx, rx) = std::sync::mpsc::channel();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let login = sso_login(&start_url, &region, move |url, code| tx.send((url, code)).unwrap());
            // Nobody approves, so the login itself must still be waiting when we stop.
            let waited = tokio::time::timeout(Duration::from_secs(20), login).await;
            assert!(waited.is_err(), "ended early: {:?}", waited.map(|r| r.map(|_| "a token")));
        });
        let (url, code) = rx.try_recv().expect("the approval page was never shown");
        assert!(url.starts_with("https://") && !code.is_empty());
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(1536), "1.5 KB");
        assert_eq!(human(5 * 1024 * MIB), "5.0 GB");
    }
}
