//! Capture the commander's current user attachments before any asynchronous
//! launch. Never parse a path from a model's prompt, tool output or arguments.
use crate::{
    threads::{Item, PromptImage},
    AppState,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ImageTurn(u64, i64);

pub(super) struct AdvisorImages {
    turn: Option<ImageTurn>,
    images: Vec<PromptImage>,
}

impl AdvisorImages {
    pub(super) fn snapshot(state: &AppState, tid: &str, pty: Option<&str>) -> Option<Self> {
        if let Some(pty) = pty {
            let (index, ts, paths) = state.terminals.commander_images(tid, pty)?;
            let images = paths
                .into_iter()
                .filter_map(|path| {
                    let mime_type = crate::lyra::prompt::image_media_type(&path)?;
                    let file = std::path::Path::new(&path);
                    Some(PromptImage {
                        name: file.file_name()?.to_string_lossy().into_owned(),
                        mime_type: mime_type.to_owned(),
                        uri: Some(reqwest::Url::from_file_path(file).ok()?.into()),
                        data: None,
                        size: None,
                    })
                })
                .collect::<Vec<_>>();
            return (!images.is_empty()).then_some(Self {
                turn: Some(ImageTurn(index as u64, ts)),
                images,
            });
        }
        let store = state.store.lock().ok()?;
        let thread = store.get(tid)?;
        Self::from_items(&thread.items)
    }

    pub(super) fn from_items(items: &[Item]) -> Option<Self> {
        // Stop at a text-only request, even when a previous turn had screenshots.
        // Background completion notifications are synthetic user messages.
        let (id, ts, attachments) = items.iter().rev().find_map(|item| match item {
            Item::User {
                id,
                ts,
                text,
                images,
            } if !text.starts_with("[后台委派已完成]\n目标：") => {
                Some((*id, *ts, images))
            }
            _ => None,
        })?;
        let images: Vec<_> = attachments
            .iter()
            .filter(|img| img.mime_type.starts_with("image/"))
            .cloned()
            .collect();
        (!images.is_empty()).then_some(Self {
            turn: Some(ImageTurn(id, ts)),
            images,
        })
    }

    pub(super) fn scoped(images:Vec<PromptImage>)->Option<Self>{
        (!images.is_empty()).then_some(Self{turn:None,images})
    }

    pub(super) fn for_delivery(
        snapshot: Option<Self>,
        delivered: Option<ImageTurn>,
    ) -> (Option<ImageTurn>, Vec<PromptImage>) {
        match snapshot {
            Some(batch) if batch.turn.is_none()||batch.turn != delivered => (batch.turn,batch.images),
            _ => (None, Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::threads::{AgentKind, Thread};
    use serde_json::json;

    #[test]
    fn only_this_users_images_are_delivered_once_per_advisor_conversation() {
        let mut thread = Thread::new(".".into(), AgentKind::Lyra, None, None, None, false);
        let attachments: Vec<PromptImage> = serde_json::from_value(json!([
            {"name":"1.png","mimeType":"image/png","data":"YWJj"},
            {"name":"notes.txt","mimeType":"text/plain","data":"YWJj"},
            {"name":"2.webp","mimeType":"image/webp","uri":"file:///two%20words.webp"}
        ]))
        .unwrap();
        thread.push_user("请看两张截图".into(), attachments.clone());
        thread.push_system("status".into(), "info");
        let snapshot = |t: &Thread| AdvisorImages::from_items(&t.items);
        let (sent, images) = AdvisorImages::for_delivery(snapshot(&thread), None);
        assert!(sent.is_some());
        assert_eq!(images.len(), 2);
        assert_eq!(images[0].data.as_deref(), Some("YWJj"));
        assert_eq!(images[1].uri.as_deref(), Some("file:///two%20words.webp"));
        thread.push_user("[后台委派已完成]\n目标：规划器".into(), vec![]);
        assert!(AdvisorImages::for_delivery(snapshot(&thread), sent)
            .1
            .is_empty());
        assert_eq!(
            AdvisorImages::for_delivery(snapshot(&thread), None).1.len(),
            2
        );
        thread.push_user("不用看图".into(), vec![]);
        assert!(snapshot(&thread).is_none());
        thread.push_user("再看".into(), attachments);
        assert_eq!(
            AdvisorImages::for_delivery(snapshot(&thread), sent).1.len(),
            2
        );
    }
}
