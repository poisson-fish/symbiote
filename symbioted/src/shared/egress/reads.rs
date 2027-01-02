//! Owned by one running turn, never by the shared Web configuration. Keep
//! only extracted text, never response headers, source HTML or credentials.
use super::{
    Failure, MAX_RESPONSE_BYTES, Result, SearchHit, Tool, ToolResult, destination, digest, page,
};
use std::collections::{HashSet, VecDeque};

#[derive(Default)]
pub(in crate::shared) struct Reads {
    seen: HashSet<String>,
    pages: VecDeque<Excerpt>,
}

struct Excerpt {
    key: String,
    text: String,
    offset: usize,
}

impl Reads {
    // Called only after checking the original tool's current permissions.
    // A repeated URL consumes its next section. Even after eviction, a
    // continuation must never silently become a fresh external disclosure.
    pub(in crate::shared) fn local(&mut self, tool: &Tool) -> Result<Option<ToolResult>> {
        if !matches!(tool, Tool::FetchPage { .. } | Tool::WebSearch { .. }) {
            return Ok(None);
        }
        // Reject before review and DNS. A malformed search link should not
        // abort the crawl or leave an action waiting for a receipt.
        if let Tool::FetchPage { url } = tool
            && destination(url).is_err()
        {
            return Ok(Some(ToolResult::UntrustedPage {
                text: "fetch_page failed before sending. Use a public HTTPS URL without credentials or a fragment.".into(),
                truncated: false,
            }));
        }
        let key = digest(serde_json::to_vec(tool)?);
        if self.seen.insert(key.clone()) {
            return Ok(None);
        }
        if let Some(index) = self.pages.iter().position(|p| p.key == key) {
            let mut saved = self.pages.remove(index).unwrap();
            let result = page(&saved.text[saved.offset..])?;
            if let ToolResult::UntrustedPage {
                text,
                truncated: true,
            } = &result
            {
                saved.offset += text.len();
                self.pages.push_back(saved);
            }
            return Ok(Some(result));
        }
        Ok(Some(match tool {
            Tool::WebSearch { .. } => ToolResult::UntrustedSearch {
                hits: vec![SearchHit {
                    title: "Duplicate search".into(),
                    url: String::new(),
                    excerpt: "Query already requested this turn. No new request sent. Use a different query or the existing results.".into(),
                }],
            },
            _ => ToolResult::UntrustedPage {
                text: "No further cached text for this URL. No new request sent. Use another source.".into(),
                truncated: false,
            },
        }))
    }

    pub(super) fn start(&mut self, tool: &Tool, data: String) -> Result<ToolResult> {
        if data.trim().is_empty() {
            return Err(Failure::InvalidResponse.into());
        }
        if data.len() > MAX_RESPONSE_BYTES {
            return Err(Failure::ResponseTooLarge.into());
        }
        let result = page(&data)?;
        if let ToolResult::UntrustedPage {
            text,
            truncated: true,
        } = &result
        {
            let mut bytes = self.pages.iter().map(|p| p.text.len()).sum::<usize>() + data.len();
            while bytes > MAX_RESPONSE_BYTES || self.pages.len() >= 16 {
                bytes -= self.pages.pop_front().unwrap().text.len();
            }
            self.pages.push_back(Excerpt {
                key: digest(serde_json::to_vec(tool)?),
                text: data,
                offset: text.len(),
            });
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MAX_PREVIEW;

    #[test]
    fn bad_links_never_reach_approval_or_the_network() -> Result<()> {
        let mut reads = Reads::default();
        for url in [
            "http://site.example/",
            "https://127.0.0.1/",
            "https://site.example/#private",
        ] {
            let result = reads.local(&Tool::FetchPage { url: url.into() })?.unwrap();
            assert!(
                matches!(result, ToolResult::UntrustedPage { text, truncated: false } if text.contains("before sending") && !text.contains(url))
            );
        }
        assert!(reads.seen.is_empty());
        Ok(())
    }

    #[test]
    fn read_the_whole_article_once_without_reloading_or_splitting_utf8() -> Result<()> {
        let mut reads = Reads::default();
        let tool = Tool::FetchPage {
            url: "https://site.example/start".into(),
        };
        let data = format!("{}later evidence", "ä😃\n\\\"".repeat(900));
        assert!(reads.local(&tool)?.is_none());
        let mut result = reads.start(&tool, data.clone())?;
        let mut seen = String::new();
        loop {
            assert!(serde_json::to_vec(&result)?.len() <= MAX_PREVIEW);
            let ToolResult::UntrustedPage { text, truncated } = result else {
                panic!()
            };
            assert!(!text.is_empty());
            seen.push_str(&text);
            if !truncated {
                break;
            }
            assert!(seen.len() < data.len());
            result = reads.local(&tool)?.expect("must stay local");
        }
        assert_eq!(seen, data);
        assert!(reads.pages.is_empty());
        assert!(reads.local(&tool)?.is_some());
        assert!(Reads::default().local(&tool)?.is_none());
        Ok(())
    }

    #[test]
    fn eviction_failed_fetches_and_repeated_queries_never_trigger_resends() -> Result<()> {
        let mut reads = Reads::default();
        let first = Tool::FetchPage {
            url: "https://one.example/".into(),
        };
        let second = Tool::FetchPage {
            url: "https://two.example/".into(),
        };
        let failed = Tool::FetchPage {
            url: "https://blocked.example/".into(),
        };
        let query = Tool::WebSearch {
            query: "news".into(),
        };
        for t in [&first, &second, &failed, &query] {
            assert!(reads.local(t)?.is_none());
        }
        reads.start(&first, "a".repeat(MAX_RESPONSE_BYTES))?;
        reads.start(&second, "b".repeat(MAX_PREVIEW * 2))?;
        assert_eq!(reads.pages.len(), 1);
        for t in [&first, &failed, &query] {
            let result = reads.local(t)?.expect("no new request");
            assert!(result.matches(t));
            assert!(serde_json::to_string(&result)?.contains("No new request sent"));
        }
        assert!(
            matches!(reads.local(&second)?, Some(ToolResult::UntrustedPage { text, .. }) if text.starts_with("bbb"))
        );
        assert!(reads.start(&failed, "  ".into()).is_err());
        Ok(())
    }
}
