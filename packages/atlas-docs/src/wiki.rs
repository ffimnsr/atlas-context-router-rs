//! Community wiki rendering for `atlas docs wiki`.

use std::collections::BTreeMap;

use crate::model::DocsView;
use crate::report::CommunityInput;

const MAX_INLINE_MEMBERS: usize = 50;

/// Render one Markdown file per community plus an `index.md` that links them.
pub fn generate_wiki(
    view: &DocsView<'_>,
    communities: &[CommunityInput],
) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut slugs: BTreeMap<String, usize> = BTreeMap::new();
    let mut links: Vec<(String, String)> = Vec::new();

    for community in communities {
        let base = slugify(&community.name);
        let count = slugs.entry(base.clone()).or_insert(0);
        *count += 1;
        let slug = if *count == 1 {
            base
        } else {
            format!("{base}-{}", *count)
        };
        let file = format!("community-{slug}.md");
        links.push((community.name.clone(), file.clone()));
        files.insert(file, render_community(community, &slug));
    }

    files.insert(
        "index.md".to_owned(),
        render_index(view, communities, &links),
    );
    files
}

fn render_community(community: &CommunityInput, slug: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", community.name));
    out.push_str(&format!("- Slug: `{slug}`\n"));
    out.push_str(&format!("- Signature: `{}`\n", community.signature));
    out.push_str(&format!("- Members: {}\n\n", community.members.len()));
    out.push_str("## Members\n\n");
    for member in community.members.iter().take(MAX_INLINE_MEMBERS) {
        out.push_str(&format!("- `{member}`\n"));
    }
    if community.members.len() > MAX_INLINE_MEMBERS {
        out.push_str(&format!(
            "- + {} more\n",
            community.members.len() - MAX_INLINE_MEMBERS
        ));
    }
    out
}

fn render_index(
    view: &DocsView<'_>,
    communities: &[CommunityInput],
    links: &[(String, String)],
) -> String {
    let mut out = String::new();
    out.push_str("# Graph Wiki\n\n");
    out.push_str(&format!("- Repository: `{}`\n", view.data().repo_root));
    out.push_str(&format!("- Generated: `{}`\n", view.data().generated_at));
    out.push_str(&format!("- Communities: {}\n\n", communities.len()));

    out.push_str("## Communities\n\n");
    if communities.is_empty() {
        out.push_str("_No persisted communities._\n\n");
    }
    for (community, file) in communities.iter().zip(links) {
        let (_, file) = file;
        out.push_str(&format!(
            "- [{}]({}) — {} member(s)\n",
            community.name,
            file,
            community.members.len()
        ));
    }
    out.push('\n');

    out.push_str("## God nodes\n\n");
    let mut nodes: Vec<(&str, usize)> = view
        .symbol_nodes()
        .map(|node| {
            let degree = view.outbound_edges(&node.qualified_name).len()
                + view.inbound_edges(&node.qualified_name).len();
            (node.qualified_name.as_str(), degree)
        })
        .collect();
    nodes.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
    for (qname, degree) in nodes.into_iter().take(10) {
        out.push_str(&format!("- `{qname}` degree={degree}\n"));
    }
    out
}

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "community".to_owned()
    } else {
        slug
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_is_deterministic_and_bounded() {
        assert_eq!(slugify("atlas-core"), "atlas-core");
        assert_eq!(slugify("Atlas Core!"), "atlas-core");
        assert_eq!(slugify(""), "community");
    }
}
