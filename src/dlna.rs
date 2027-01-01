//! Citește catalogul ReadyMedia așa cum îl vede televizorul.
use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result};
use roxmltree::{Document, Node};

pub struct Item {
    pub folders: Vec<String>,
    pub title: String,
    pub size: i64,
    pub url: String,
}

pub struct Dlna {
    url: String,
    agent: ureq::Agent,
}

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.descendants().find(|n| n.tag_name().name() == name)
}

fn text(node: Node, name: &str) -> String {
    node.descendants().find(|n| n.tag_name().name() == name).and_then(|n| n.text()).unwrap_or_default().into()
}

impl Dlna {
    pub fn new(url: &str) -> Self {
        let agent =
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(10))).proxy(None).build().into();
        Self { url: url.into(), agent }
    }

    pub fn server_name(&self) -> Result<String> {
        let xml = self.agent.get(format!("{}/rootDesc.xml", self.url)).call()?.body_mut().read_to_string()?;
        Ok(text(Document::parse(&xml)?.root(), "friendlyName"))
    }

    fn browse(&self, id: &str, start: usize) -> Result<String> {
        let body = format!(
            r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:Browse xmlns:u="urn:schemas-upnp-org:service:ContentDirectory:1"><ObjectID>{id}</ObjectID><BrowseFlag>BrowseDirectChildren</BrowseFlag><Filter>*</Filter><StartingIndex>{start}</StartingIndex><RequestedCount>200</RequestedCount><SortCriteria></SortCriteria></u:Browse></s:Body></s:Envelope>"#
        );
        Ok(self
            .agent
            .post(format!("{}/ctl/ContentDir", self.url))
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("SOAPAction", "\"urn:schemas-upnp-org:service:ContentDirectory:1#Browse\"")
            .send(&body)?
            .body_mut()
            .read_to_string()?)
    }

    /// Parcurge vederea pe dosare, a cărei rădăcină este obiectul 64.
    pub fn catalogue(&self) -> Result<Vec<Item>> {
        let (mut found, mut queue, mut seen) = (vec![], vec![("64".to_string(), vec![])], HashSet::new());
        while let Some((id, folders)) = queue.pop() {
            if folders.len() > 12 || !seen.insert(id.clone()) {
                continue;
            }
            let mut start = 0;
            loop {
                let reply = self.browse(&id, start)?;
                let reply = Document::parse(&reply)?;
                let didl = text(reply.root(), "Result");
                let total: usize = text(reply.root(), "TotalMatches").parse().context("Răspuns DLNA invalid")?;
                let didl = Document::parse(&didl)?;
                let nodes: Vec<_> = didl.root_element().children().filter(Node::is_element).collect();
                for node in &nodes {
                    let title = text(*node, "title");
                    if node.tag_name().name() == "container" {
                        let path = folders.iter().cloned().chain([title]).collect();
                        queue.push((node.attribute("id").unwrap_or_default().into(), path));
                    } else if let Some(res) = child(*node, "res") {
                        found.push(Item {
                            folders: folders.clone(),
                            title,
                            size: res.attribute("size").and_then(|s| s.parse().ok()).unwrap_or(0),
                            url: res.text().unwrap_or_default().into(),
                        });
                    }
                }
                start += nodes.len();
                if nodes.is_empty() || start >= total {
                    break;
                }
            }
        }
        Ok(found)
    }

    /// Televizorul cere fișierul pe bucăți; verificăm exact asta.
    pub fn serves(&self, url: &str) -> bool {
        let Some(path) = url.split_once("://").and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..])) else {
            return false;
        };
        let reply = self.agent.get(format!("{}{path}", self.url)).header("Range", "bytes=0-1023").call();
        reply.is_ok_and(|mut r| {
            r.status() == 206 && r.body_mut().with_config().limit(4096).read_to_vec().is_ok_and(|b| b.len() == 1024)
        })
    }
}

/// Un televizor sau alt aparat redă acum ceva. Schimbarea titlului schimbă adresa filmului, deci l-ar întrerupe.
pub fn streaming(url: &str) -> bool {
    let Some(port) = url.rsplit(':').next().and_then(|p| p.trim_end_matches('/').parse().ok()) else { return false };
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|f| std::fs::read_to_string(f).is_ok_and(|t| connected(&t, port)))
}

/// Conexiuni deschise către `port`, în afara celor de pe acest calculator.
fn connected(table: &str, port: u16) -> bool {
    table.lines().skip(1).any(|l| {
        let c: Vec<_> = l.split_whitespace().take(4).collect();
        c.len() == 4 && c[1].ends_with(&format!(":{port:04X}")) && c[3] == "01"
            && !c[2].split(':').next().is_some_and(|ip| ip.ends_with("0100007F"))
    })
}

/// Potrivire după dosar și dimensiune. `title` e titlul dat de noi; până îl preia, ReadyMedia folosește numele fișierului.
pub fn find<'a>(items: &'a [Item], library: &str, target: &str, title: &str, size: i64) -> Option<&'a Item> {
    let mut parts: Vec<&str> = target.strip_suffix(".mp4").unwrap_or(target).split('/').collect();
    let name = parts.pop()?;
    let hits: Vec<_> = items
        .iter()
        .filter(|i| i.size == size)
        .filter(|i| {
            i.folders == parts || i.folders.first().is_some_and(|f| f == library) && i.folders[1..] == parts[..]
        })
        .collect();
    hits.iter().find(|i| i.title == title || i.title == name).or(if hits.len() == 1 { hits.first() } else { None }).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_who_is_watching() {
        let table = |remote: &str, state: &str| format!("sl local_address rem_address st\n 0: 8D01A8C0:2008 {remote} {state} 0\n");
        assert!(connected(&table("3201A8C0:C350", "01"), 8200));
        assert!(!connected(&table("0100007F:C350", "01"), 8200) && !connected(&table("3201A8C0:C350", "06"), 8200));
        assert!(!connected(&table("3201A8C0:C350", "01"), 8201));
    }

    #[test]
    fn matches_both_layouts() {
        let item = |folders: &[&str]| Item {
            folders: folders.iter().map(|s| s.to_string()).collect(),
            title: "E01".into(),
            size: 5,
            url: String::new(),
        };
        let target = "Seriale/Show/Sezonul 01/E01.mp4";
        for path in [&["Seriale", "Show", "Sezonul 01"][..], &["TV", "Seriale", "Show", "Sezonul 01"]] {
            let items = [item(&["Altul"]), item(path)];
            assert_eq!(find(&items, "TV", target, "", 5).unwrap().folders, path);
            assert!(find(&items, "TV", target, "", 6).is_none());
        }
        assert!(find(&[item(&["TV"])], "TV", "E01.mp4", "", 5).is_some());
    }
}
