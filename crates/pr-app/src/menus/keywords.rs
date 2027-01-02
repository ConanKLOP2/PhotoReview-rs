//! Rust-only, no C# counterpart: the "Keywords" submenu inside the rating submenu of the right-click menu, to take a
//! word off the photo or to put a word of the folder on it without typing.

use crate::localization::keyword_texts;
use crate::menus::library::shorten;
use crate::menus::model::{MenuItemKind, MenuItemModel};
use crate::viewmodels::main::KeywordTarget;

/// Id of the submenu; every id inside it starts with this and a dot.
pub const SUBMENU_ID: &str = "Rating.Keywords";

/// Words of the folder offered to add.
pub const MAX_SUGGESTIONS: usize = 12;

/// What the menu is built from, taken when it opens.
#[derive(Debug, Clone)]
pub struct KeywordMenuState {
    pub language: String,
    /// The photo of the menu: a choice after another photo came on screen does nothing.
    pub target: KeywordTarget,
    /// The words of the photo; `None` while its sidecar was not read.
    pub current: Option<Vec<String>>,
    /// Words of the folder the photo does not have, the most used first.
    pub suggestions: Vec<String>,
}

/// What each command id of the submenu does.
#[derive(Debug)]
pub struct KeywordMenu {
    pub target: KeywordTarget,
    /// `(id, word, add)`.
    actions: Vec<(String, String, bool)>,
}

impl KeywordMenu {
    /// The word of the entry `id`, and whether it is added (else removed).
    pub fn action(&self, id: &str) -> Option<(&str, bool)> {
        self.actions
            .iter()
            .find_map(|(other, word, add)| (other == id).then_some((word.as_str(), *add)))
    }
}

fn item(id: String, kind: MenuItemKind, text: String, enabled: bool) -> MenuItemModel {
    MenuItemModel {
        id,
        kind,
        text: text.clone(),
        shortcut_text: None,
        is_enabled: enabled,
        is_checked: false,
        children: Vec::new(),
        automation_name: Some(text),
    }
}

/// Puts the submenu at the end of the rating submenu of `entries` (`menus::rating::entries`).
pub fn add_to(entries: &mut [MenuItemModel; 2], state: &KeywordMenuState) -> KeywordMenu {
    let code = state.language.as_str();
    let mut menu = KeywordMenu {
        target: state.target.clone(),
        actions: Vec::new(),
    };
    let mut children = Vec::new();
    let note = |name: &str, text: String| item(format!("{SUBMENU_ID}.{name}"), MenuItemKind::Command, text, false);
    match &state.current {
        None => children.push(note("NotRead", keyword_texts::not_read(code))),
        Some(words) if words.is_empty() => children.push(note("None", keyword_texts::none_on_photo(code))),
        Some(words) => {
            for (position, word) in words.iter().enumerate() {
                let id = format!("{SUBMENU_ID}.Remove.{position}");
                let text = keyword_texts::remove_word(code, &shorten(word));
                menu.actions.push((id.clone(), word.clone(), false));
                children.push(item(id, MenuItemKind::Command, text, true));
            }
        }
    }
    for (position, word) in state.suggestions.iter().enumerate() {
        let id = format!("{SUBMENU_ID}.Add.{position}");
        let text = keyword_texts::add_word(code, &shorten(word));
        menu.actions.push((id.clone(), word.clone(), true));
        children.push(item(id, MenuItemKind::Command, text, true));
    }
    let [_, rating] = entries;
    let mut submenu = item(
        SUBMENU_ID.to_owned(),
        MenuItemKind::Submenu,
        keyword_texts::submenu(code),
        true,
    );
    submenu.children = children;
    rating.children.push(submenu);
    menu
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menus::builder::separator;

    #[test]
    fn the_words_of_the_photo_are_removed_and_those_of_the_folder_added() {
        let state = KeywordMenuState {
            language: "en".to_owned(),
            target: KeywordTarget {
                photos: vec!["a.jpg".to_owned()],
                folder_epoch: 1,
            },
            current: Some(vec!["sea".to_owned()]),
            suggestions: vec!["sky".to_owned()],
        };
        let mut entries = [separator("s".to_owned()), separator("r".to_owned())];
        let menu = add_to(&mut entries, &state);
        assert_eq!(entries[1].children[0].children.len(), 2);
        assert_eq!(menu.action("Rating.Keywords.Remove.0"), Some(("sea", false)));
        assert_eq!(menu.action("Rating.Keywords.Add.0"), Some(("sky", true)));
        let unread = KeywordMenuState { current: None, ..state };
        let menu = add_to(&mut entries, &unread);
        assert_eq!(menu.action("Rating.Keywords.Remove.0"), None);
    }
}
