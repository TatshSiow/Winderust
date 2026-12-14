use std::io;

use semver::Version;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

// gh api --paginate --slurp returns an array of pages. Rebuild from the
// complete published set so withdrawing a release can also clear a channel.
fn manifest(pages: Vec<Vec<Release>>) -> Value {
    let mut stable = None;
    let mut pre_release = None;
    for release in pages.into_iter().flatten().filter(|r| !r.draft) {
        let Some(version) = release
            .tag_name
            .strip_prefix('v')
            .and_then(|tag| Version::parse(tag).ok())
        else {
            continue;
        };
        if !release.prerelease && version.pre.is_empty() {
            select_latest(&mut stable, &version);
        }
        select_latest(&mut pre_release, &version);
    }
    json!({
        "stable": stable.map(|v| v.to_string()),
        "pre_release": pre_release.map(|v| v.to_string()),
    })
}

fn select_latest(latest: &mut Option<Version>, candidate: &Version) {
    if latest
        .as_ref()
        .is_none_or(|current| candidate.cmp_precedence(current).is_gt())
    {
        *latest = Some(candidate.clone());
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pages = serde_json::from_reader(io::stdin().lock())?;
    println!("{}", manifest(pages));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn published(tag: &str, prerelease: bool) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease,
        }
    }

    #[test]
    fn excludes_drafts_and_non_release_tags_across_pages() {
        let draft = Release {
            draft: true,
            ..published("v3.0.0", false)
        };
        let pages = vec![
            vec![draft, published("v1.0.0-alpha.2", true)],
            vec![
                published("v1.0.0-alpha.10", false),
                published("v2.0", false),
            ],
        ];
        assert_eq!(
            manifest(pages),
            json!({"stable": null, "pre_release": "1.0.0-alpha.10"})
        );
    }

    #[test]
    fn channels_follow_semver_and_github_publication_status() {
        let page = vec![published("v1.0.0", false), published("v2.0.0", true)];
        assert_eq!(
            manifest(vec![page]),
            json!({"stable": "1.0.0", "pre_release": "2.0.0"})
        );
        assert_eq!(
            manifest(vec![vec![published("v1.0.0", false)]]),
            json!({"stable": "1.0.0", "pre_release": "1.0.0"})
        );
        assert_eq!(
            manifest(vec![vec![]]),
            json!({"stable": null, "pre_release": null})
        );
    }
}
