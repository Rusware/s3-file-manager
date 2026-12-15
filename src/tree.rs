//! The folder tree in the sidebar: buckets, and the folders in them, opened one level at a time.

use crate::s3::{Entry, R, S3};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// A folder (or a bucket, with `prefix` "") whose children have been asked for.
#[derive(Default)]
pub struct Node {
    /// The folders directly inside, by full prefix ("photos/2026/"). `None` while loading.
    pub children: Option<R<Vec<String>>>,
    /// Where the listing stopped, when there is more to read.
    pub more: Option<String>,
}

/// Which folders are expanded, and what is known about them.
#[derive(Default)]
pub struct Tree {
    /// Expanded (bucket, prefix) pairs. Kept between runs, per account.
    pub open: BTreeSet<(String, String)>,
    pub nodes: HashMap<(String, String), Node>,
}

/// What a click in the tree asks for, done once the tree is drawn.
pub enum Ask {
    Toggle((String, String)),
    More((String, String)),
}

/// The folders among one page of a listing.
pub fn folders(entries: Vec<Entry>) -> Vec<String> {
    entries.into_iter().filter(|e| e.is_dir).map(|e| e.key).collect()
}

/// One page of the folders directly inside `prefix`, and where the next page starts.
pub async fn page(s3: Arc<S3>, bucket: String, prefix: String, after: Option<String>) -> R<(Vec<String>, Option<String>)> {
    let (entries, next) = s3.list_page(&bucket, &prefix, true, after).await?;
    Ok((folders(entries), next))
}

/// The folders `prefix` sits inside, from the top: "a/b/c/" gives "a/" and "a/b/".
pub fn ancestors(prefix: &str) -> Vec<String> {
    let ends = prefix.match_indices('/').map(|(i, _)| i + 1);
    ends.map(|end| prefix[..end].to_owned()).filter(|p| p != prefix).collect()
}

/// The last part of a folder's prefix, for its row: "photos/2026/" is "2026".
pub fn name(prefix: &str) -> &str {
    prefix.trim_end_matches('/').rsplit('/').next().unwrap_or(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_named_and_nested_by_prefix() {
        assert_eq!(name("photos/2026/"), "2026");
        assert_eq!(name("brand/"), "brand");
        assert_eq!(ancestors("a/b/c/"), ["a/", "a/b/"]);
        assert_eq!(ancestors("a/"), Vec::<String>::new());
        assert_eq!(ancestors(""), Vec::<String>::new());
        let entry = |key: &str, is_dir| Entry { key: key.into(), is_dir, ..Default::default() };
        assert_eq!(folders(vec![entry("a/", true), entry("b.txt", false), entry("c/", true)]), ["a/", "c/"]);
    }
}
