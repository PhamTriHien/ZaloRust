use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::ui::emoticons::{split_keyword_tokens, strip_vietnamese_diacritics};

pub const ZALO_EMOJI_SHEET_URL: &str = "https://chat.zalo.me/assets/emoji.1e7786c93c8a0c1773f165e2de2fd129.png";
pub const ZALO_EMOJI_SHEET_KEY: &str = "zalo_emoji_sheet_atlas";
pub const ZALO_EMOJI_SHEET_COLS: u32 = 51;
pub const ZALO_EMOJI_SHEET_ROWS: u32 = 41;
pub const ZALO_EMOJI_CELL_PX: u32 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZaloEmojiItem {
    pub key: &'static str,
    pub wire: &'static str,
    pub col: u8,
    pub row: u8,
    pub category: u8,
    pub is_zalo_custom: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZaloEmojiSpan {
    pub start: usize,
    pub end: usize,
    pub col_row: Option<(u8, u8)>,
    pub is_ascii_emoticon: bool,
}

pub const ZALO_EMOJI_CATEGORIES: [(&str, &str, u8, u8); 9] = [
    ("Cảm xúc", "Zalo", 42, 8),
    ("Con người", "People", 27, 21),
    ("Tự nhiên", "Nature", 14, 24),
    ("Đồ ăn", "Food & Drink", 8, 16),
    ("Hoạt động", "Activity", 3, 19),
    ("Du lịch", "Travel & places", 30, 41),
    ("Đồ vật", "Objects", 21, 14),
    ("Biểu tượng", "Symbols", 5, 11),
    ("Quốc gia", "Flags", 39, 40),
];

pub const ZALO_HIDDEN_EMOTICONS: &[(&str, u8, u8)] = &[
    (";8", 43, 5),
    (":-|", 44, 5),
    (":+", 44, 6),
    (":hanclap", 42, 32),
];

pub const ZALO_PICKER_ITEMS: &[ZaloEmojiItem] = &[
    ZaloEmojiItem { key: ":)", wire: ":)", col: 42, row: 8, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":~", wire: ":~", col: 43, row: 16, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":b", wire: ":b", col: 42, row: 13, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":')", wire: ":')", col: 42, row: 3, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "8-)", wire: "8-)", col: 42, row: 19, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-((", wire: ":-((", col: 43, row: 2, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":$", wire: ":$", col: 42, row: 9, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":3", wire: ":3", col: 42, row: 16, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":z", wire: ":z", col: 43, row: 21, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":((", wire: ":((", col: 42, row: 39, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "&-(", wire: "&-(", col: 43, row: 15, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-h", wire: ":-h", col: 43, row: 3, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":p", wire: ":p", col: 42, row: 17, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":d", wire: ":d", col: 42, row: 1, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":o", wire: ":o", col: 43, row: 9, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":(", wire: ":(", col: 42, row: 35, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-)", wire: ";-)", col: 42, row: 21, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "--b", wire: "--b", col: 43, row: 13, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":))", wire: ":))", col: 42, row: 5, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-*", wire: ":-*", col: 42, row: 14, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";p", wire: ";p", col: 42, row: 10, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-d", wire: ";-d", col: 42, row: 12, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-showlove", wire: "/-showlove", col: 42, row: 11, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";d", wire: ";d", col: 42, row: 25, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";o", wire: ";o", col: 42, row: 36, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";g", wire: ";g", col: 42, row: 18, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "|-)", wire: "|-)", col: 43, row: 19, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":!", wire: ":!", col: 43, row: 1, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":l", wire: ":l", col: 42, row: 29, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":>", wire: ":>", col: 42, row: 4, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":;", wire: ":;", col: 42, row: 20, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";f", wire: ";f", col: 42, row: 24, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":v", wire: ":v", col: 42, row: 23, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":wipe", wire: ":wipe", col: 43, row: 14, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-dig", wire: ":-dig", col: 42, row: 33, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":handclap", wire: ":handclap", col: 42, row: 32, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "b-)", wire: "b-)", col: 42, row: 2, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-r", wire: ":-r", col: 42, row: 30, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-<", wire: ":-<", col: 42, row: 27, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-o", wire: ":-o", col: 43, row: 20, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-s", wire: ";-s", col: 43, row: 4, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";?", wire: ";?", col: 43, row: 8, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-x", wire: ";-x", col: 42, row: 31, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-f", wire: ":-f", col: 43, row: 17, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "8*)", wire: "8*)", col: 43, row: 11, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";!", wire: ";!", col: 42, row: 41, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-!", wire: ";-!", col: 43, row: 22, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";xx", wire: ";xx", col: 43, row: 6, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-bye", wire: ":-bye", col: 42, row: 6, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ">-|", wire: ">-|", col: 42, row: 34, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "p-(", wire: "p-(", col: 42, row: 37, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":--|", wire: ":--|", col: 42, row: 38, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":q", wire: ":q", col: 43, row: 5, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "x-)", wire: "x-)", col: 42, row: 22, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":*", wire: ":*", col: 42, row: 15, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-a", wire: ";-a", col: 43, row: 10, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "8*", wire: "8*", col: 42, row: 40, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":|", wire: ":|", col: 42, row: 28, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":x", wire: ":x", col: 43, row: 12, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":t", wire: ":t", col: 43, row: 18, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ";-/", wire: ";-/", col: 43, row: 7, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":-l", wire: ":-l", col: 42, row: 26, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "$-)", wire: "$-)", col: 42, row: 7, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-beer", wire: "/-beer", col: 43, row: 23, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-coffee", wire: "/-coffee", col: 43, row: 24, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-rose", wire: "/-rose", col: 43, row: 25, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-fade", wire: "/-fade", col: 43, row: 26, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-bd", wire: "/-bd", col: 43, row: 27, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-bome", wire: "/-bome", col: 43, row: 28, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-cake", wire: "/-cake", col: 43, row: 29, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-heart", wire: "/-heart", col: 43, row: 30, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-break", wire: "/-break", col: 43, row: 31, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-shit", wire: "/-shit", col: 43, row: 32, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-li", wire: "/-li", col: 43, row: 33, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-flag", wire: "/-flag", col: 44, row: 4, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-strong", wire: "/-strong", col: 43, row: 34, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-weak", wire: "/-weak", col: 43, row: 35, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-ok", wire: "/-ok", col: 43, row: 36, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-v", wire: "/-v", col: 43, row: 37, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-thanks", wire: "/-thanks", col: 43, row: 38, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-punch", wire: "/-punch", col: 43, row: 39, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-share", wire: "/-share", col: 43, row: 40, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "_()_", wire: "_()_", col: 43, row: 41, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-no", wire: "/-no", col: 44, row: 1, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-bad", wire: "/-bad", col: 44, row: 2, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: "/-loveu", wire: "/-loveu", col: 44, row: 3, category: 0, is_zalo_custom: true },
    ZaloEmojiItem { key: ":grinning:", wire: "😀", col: 27, row: 21, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":grimacing:", wire: "😬", col: 28, row: 24, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":grin:", wire: "😁", col: 27, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":joy:", wire: "😂", col: 27, row: 23, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smiley:", wire: "😃", col: 27, row: 24, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smile:", wire: "😄", col: 27, row: 25, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sweat_smile:", wire: "😅", col: 27, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":laughing:", wire: "😆", col: 27, row: 27, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":innocent:", wire: "😇", col: 27, row: 28, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wink:", wire: "😉", col: 27, row: 30, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":blush:", wire: "😊", col: 27, row: 31, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":slightly_smiling_face:", wire: "🙂", col: 29, row: 5, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":upside_down_face:", wire: "🙃", col: 29, row: 6, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":relaxed:", wire: "☺\u{FE0F}", col: 2, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":yum:", wire: "😋", col: 27, row: 32, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":relieved:", wire: "😌", col: 27, row: 33, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heart_eyes:", wire: "😍", col: 27, row: 34, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kissing_heart:", wire: "😘", col: 28, row: 4, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kissing:", wire: "😗", col: 28, row: 3, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kissing_smiling_eyes:", wire: "😙", col: 28, row: 5, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kissing_closed_eyes:", wire: "😚", col: 28, row: 6, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stuck_out_tongue_winking_eye:", wire: "😜", col: 28, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stuck_out_tongue_closed_eyes:", wire: "😝", col: 28, row: 9, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stuck_out_tongue:", wire: "😛", col: 28, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":money_mouth_face:", wire: "🤑", col: 33, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":nerd_face:", wire: "🤓", col: 33, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sunglasses:", wire: "😎", col: 27, row: 35, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hugging_face:", wire: "🤗", col: 33, row: 14, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smirk:", wire: "😏", col: 27, row: 36, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_mouth:", wire: "😶", col: 28, row: 34, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":neutral_face:", wire: "😐", col: 27, row: 37, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":expressionless:", wire: "😑", col: 27, row: 38, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":unamused:", wire: "😒", col: 27, row: 39, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":face_with_rolling_eyes:", wire: "🙄", col: 29, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":thinking_face:", wire: "🤔", col: 33, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flushed:", wire: "😳", col: 28, row: 31, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":disappointed:", wire: "😞", col: 28, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":worried:", wire: "😟", col: 28, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":angry:", wire: "😠", col: 28, row: 12, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rage:", wire: "😡", col: 28, row: 13, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pensive:", wire: "😔", col: 27, row: 41, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":confused:", wire: "😕", col: 28, row: 1, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":slightly_frowning_face:", wire: "🙁", col: 29, row: 4, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_frowning_face:", wire: "☹\u{FE0F}", col: 2, row: 25, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":persevere:", wire: "😣", col: 28, row: 15, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":confounded:", wire: "😖", col: 28, row: 2, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tired_face:", wire: "😫", col: 28, row: 23, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":weary:", wire: "😩", col: 28, row: 21, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":triumph:", wire: "😤", col: 28, row: 16, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":open_mouth:", wire: "😮", col: 28, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scream:", wire: "😱", col: 28, row: 29, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fearful:", wire: "😨", col: 28, row: 20, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cold_sweat:", wire: "😰", col: 28, row: 28, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hushed:", wire: "😯", col: 28, row: 27, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":frowning:", wire: "😦", col: 28, row: 18, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":anguished:", wire: "😧", col: 28, row: 19, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cry:", wire: "😢", col: 28, row: 14, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":disappointed_relieved:", wire: "😥", col: 28, row: 17, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sleepy:", wire: "😪", col: 28, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sweat:", wire: "😓", col: 27, row: 40, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sob:", wire: "😭", col: 28, row: 25, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dizzy_face:", wire: "😵", col: 28, row: 33, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":astonished:", wire: "😲", col: 28, row: 30, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":zipper_mouth_face:", wire: "🤐", col: 33, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mask:", wire: "😷", col: 28, row: 35, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":face_with_thermometer:", wire: "🤒", col: 33, row: 9, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":face_with_head_bandage:", wire: "🤕", col: 33, row: 12, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sleeping:", wire: "😴", col: 28, row: 32, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":zzz:", wire: "💤", col: 21, row: 17, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hankey:", wire: "💩", col: 21, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smiling_imp:", wire: "😈", col: 27, row: 29, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":imp:", wire: "👿", col: 19, row: 32, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":japanese_ogre:", wire: "👹", col: 19, row: 21, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":japanese_goblin:", wire: "👺", col: 19, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":skull:", wire: "💀", col: 19, row: 33, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ghost:", wire: "👻", col: 19, row: 23, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":alien:", wire: "👽", col: 19, row: 30, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":robot_face:", wire: "🤖", col: 33, row: 13, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smiley_cat:", wire: "😺", col: 28, row: 38, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smile_cat:", wire: "😸", col: 28, row: 36, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":joy_cat:", wire: "😹", col: 28, row: 37, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heart_eyes_cat:", wire: "😻", col: 28, row: 39, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smirk_cat:", wire: "😼", col: 28, row: 40, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kissing_cat:", wire: "😽", col: 28, row: 41, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scream_cat:", wire: "🙀", col: 29, row: 3, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crying_cat_face:", wire: "😿", col: 29, row: 2, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pouting_cat:", wire: "😾", col: 29, row: 1, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":raised_hands:", wire: "🙌", col: 29, row: 35, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clap:", wire: "👏", col: 16, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wave:", wire: "👋", col: 15, row: 39, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":+1:", wire: "👍", col: 16, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":-1:", wire: "👎", col: 16, row: 16, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":facepunch:", wire: "👊", col: 15, row: 33, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fist:", wire: "✊", col: 4, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":v:", wire: "✌", col: 4, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ok_hand:", wire: "👌", col: 16, row: 4, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hand:", wire: "✋", col: 4, row: 16, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":open_hands:", wire: "👐", col: 16, row: 28, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":muscle:", wire: "💪", col: 21, row: 23, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pray:", wire: "🙏", col: 30, row: 12, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":point_up:", wire: "☝", col: 2, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":point_up_2:", wire: "👆", col: 15, row: 9, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":point_down:", wire: "👇", col: 15, row: 15, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":point_left:", wire: "👈", col: 15, row: 21, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":point_right:", wire: "👉", col: 15, row: 27, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":middle_finger:", wire: "🖕", col: 26, row: 25, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":raised_hand_with_fingers_splayed:", wire: "🖐", col: 26, row: 19, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":the_horns:", wire: "🤘", col: 33, row: 15, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spock-hand:", wire: "🖖", col: 26, row: 31, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":writing_hand:", wire: "✍", col: 4, row: 28, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":nail_care:", wire: "💅", col: 20, row: 12, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lips:", wire: "👄", col: 15, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tongue:", wire: "👅", col: 15, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ear:", wire: "👂", col: 14, row: 36, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":nose:", wire: "👃", col: 15, row: 1, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eye:", wire: "👁", col: 14, row: 35, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eyes:", wire: "👀", col: 14, row: 34, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bust_in_silhouette:", wire: "👤", col: 17, row: 12, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":busts_in_silhouette:", wire: "👥", col: 17, row: 13, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":speaking_head_in_silhouette:", wire: "🗣", col: 27, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":baby:", wire: "👶", col: 19, row: 3, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":boy:", wire: "👦", col: 17, row: 14, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":girl:", wire: "👧", col: 17, row: 20, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man:", wire: "👨", col: 17, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman:", wire: "👩", col: 17, row: 32, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":person_with_blond_hair:", wire: "👱", col: 18, row: 14, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":older_man:", wire: "👴", col: 18, row: 32, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":older_woman:", wire: "👵", col: 18, row: 38, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man_with_gua_pi_mao:", wire: "👲", col: 18, row: 20, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man_with_turban:", wire: "👳", col: 18, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cop:", wire: "👮", col: 18, row: 1, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":construction_worker:", wire: "👷", col: 19, row: 9, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":guardsman:", wire: "💂", col: 19, row: 40, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sleuth_or_spy:", wire: "🕵", col: 26, row: 4, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":santa:", wire: "🎅", col: 9, row: 30, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":angel:", wire: "👼", col: 19, row: 24, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":princess:", wire: "👸", col: 19, row: 15, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bride_with_veil:", wire: "👰", col: 18, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":walking:", wire: "🚶", col: 32, row: 5, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":runner:", wire: "🏃", col: 11, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dancer:", wire: "💃", col: 20, row: 5, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dancers:", wire: "👯", col: 18, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":couple:", wire: "👫", col: 17, row: 39, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":two_men_holding_hands:", wire: "👬", col: 17, row: 40, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":two_women_holding_hands:", wire: "👭", col: 17, row: 41, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bow:", wire: "🙇", col: 29, row: 20, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":information_desk_person:", wire: "💁", col: 19, row: 34, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_good:", wire: "🙅", col: 29, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ok_woman:", wire: "🙆", col: 29, row: 14, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":raising_hand:", wire: "🙋", col: 29, row: 29, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":person_with_pouting_face:", wire: "🙎", col: 30, row: 6, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":person_frowning:", wire: "🙍", col: 29, row: 41, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":haircut:", wire: "💇", col: 20, row: 24, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":massage:", wire: "💆", col: 20, row: 18, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":couple_with_heart:", wire: "💑", col: 20, row: 39, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-heart-woman:", wire: "👩\u{200D}❤\u{FE0F}\u{200D}👩", col: 40, row: 25, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-heart-man:", wire: "👨\u{200D}❤\u{FE0F}\u{200D}👨", col: 40, row: 18, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":couplekiss:", wire: "💏", col: 20, row: 37, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-kiss-woman:", wire: "👩\u{200D}❤\u{FE0F}\u{200D}💋\u{200D}👩", col: 40, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-kiss-man:", wire: "👨\u{200D}❤\u{FE0F}\u{200D}💋\u{200D}👨", col: 40, row: 19, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":family:", wire: "👪", col: 17, row: 38, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-woman-girl:", wire: "👨\u{200D}👩\u{200D}👧", col: 40, row: 15, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-woman-girl-boy:", wire: "👨\u{200D}👩\u{200D}👧\u{200D}👦", col: 40, row: 16, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-woman-boy-boy:", wire: "👨\u{200D}👩\u{200D}👦\u{200D}👦", col: 40, row: 14, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-woman-girl-girl:", wire: "👨\u{200D}👩\u{200D}👧\u{200D}👧", col: 40, row: 17, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-woman-boy:", wire: "👩\u{200D}👩\u{200D}👦", col: 40, row: 20, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-woman-girl:", wire: "👩\u{200D}👩\u{200D}👧", col: 40, row: 22, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-woman-girl-boy:", wire: "👩\u{200D}👩\u{200D}👧\u{200D}👦", col: 40, row: 23, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-woman-boy-boy:", wire: "👩\u{200D}👩\u{200D}👦\u{200D}👦", col: 40, row: 21, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":woman-woman-girl-girl:", wire: "👩\u{200D}👩\u{200D}👧\u{200D}👧", col: 40, row: 24, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-man-boy:", wire: "👨\u{200D}👨\u{200D}👦", col: 40, row: 9, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-man-girl:", wire: "👨\u{200D}👨\u{200D}👧", col: 40, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-man-girl-boy:", wire: "👨\u{200D}👨\u{200D}👧\u{200D}👦", col: 40, row: 12, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-man-boy-boy:", wire: "👨\u{200D}👨\u{200D}👦\u{200D}👦", col: 40, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man-man-girl-girl:", wire: "👨\u{200D}👨\u{200D}👧\u{200D}👧", col: 40, row: 13, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":womans_clothes:", wire: "👚", col: 17, row: 2, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shirt:", wire: "👕", col: 16, row: 38, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":jeans:", wire: "👖", col: 16, row: 39, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":necktie:", wire: "👔", col: 16, row: 37, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dress:", wire: "👗", col: 16, row: 40, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bikini:", wire: "👙", col: 17, row: 1, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kimono:", wire: "👘", col: 16, row: 41, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lipstick:", wire: "💄", col: 20, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kiss:", wire: "💋", col: 20, row: 33, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":footprints:", wire: "👣", col: 17, row: 11, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":high_heel:", wire: "👠", col: 17, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sandal:", wire: "👡", col: 17, row: 9, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":boot:", wire: "👢", col: 17, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mans_shoe:", wire: "👞", col: 17, row: 6, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":athletic_shoe:", wire: "👟", col: 17, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":womans_hat:", wire: "👒", col: 16, row: 35, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tophat:", wire: "🎩", col: 10, row: 25, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":helmet_with_white_cross:", wire: "⛑", col: 3, row: 26, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mortar_board:", wire: "🎓", col: 10, row: 8, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crown:", wire: "👑", col: 16, row: 34, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":school_satchel:", wire: "🎒", col: 10, row: 7, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pouch:", wire: "👝", col: 17, row: 5, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":purse:", wire: "👛", col: 17, row: 3, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":handbag:", wire: "👜", col: 17, row: 4, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":briefcase:", wire: "💼", col: 22, row: 5, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eyeglasses:", wire: "👓", col: 16, row: 36, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dark_sunglasses:", wire: "🕶", col: 26, row: 10, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ring:", wire: "💍", col: 20, row: 35, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":closed_umbrella:", wire: "🌂", col: 6, row: 24, category: 1, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dog:", wire: "🐶", col: 14, row: 24, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cat:", wire: "🐱", col: 14, row: 19, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mouse:", wire: "🐭", col: 14, row: 15, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hamster:", wire: "🐹", col: 14, row: 27, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rabbit:", wire: "🐰", col: 14, row: 18, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bear:", wire: "🐻", col: 14, row: 29, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":panda_face:", wire: "🐼", col: 14, row: 30, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":koala:", wire: "🐨", col: 14, row: 10, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tiger:", wire: "🐯", col: 14, row: 17, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lion_face:", wire: "🦁", col: 33, row: 22, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cow:", wire: "🐮", col: 14, row: 16, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pig:", wire: "🐷", col: 14, row: 25, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pig_nose:", wire: "🐽", col: 14, row: 31, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":frog:", wire: "🐸", col: 14, row: 26, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":octopus:", wire: "🐙", col: 13, row: 36, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":monkey_face:", wire: "🐵", col: 14, row: 23, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":see_no_evil:", wire: "🙈", col: 29, row: 26, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hear_no_evil:", wire: "🙉", col: 29, row: 27, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":speak_no_evil:", wire: "🙊", col: 29, row: 28, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":monkey:", wire: "🐒", col: 13, row: 29, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chicken:", wire: "🐔", col: 13, row: 31, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":penguin:", wire: "🐧", col: 14, row: 9, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bird:", wire: "🐦", col: 14, row: 8, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":baby_chick:", wire: "🐤", col: 14, row: 6, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hatching_chick:", wire: "🐣", col: 14, row: 5, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hatched_chick:", wire: "🐥", col: 14, row: 7, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wolf:", wire: "🐺", col: 14, row: 28, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":boar:", wire: "🐗", col: 13, row: 34, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":horse:", wire: "🐴", col: 14, row: 22, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":unicorn_face:", wire: "🦄", col: 33, row: 25, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bee:", wire: "🐝", col: 13, row: 40, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bug:", wire: "🐛", col: 13, row: 38, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snail:", wire: "🐌", col: 13, row: 23, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":beetle:", wire: "🐞", col: 13, row: 41, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ant:", wire: "🐜", col: 13, row: 39, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spider:", wire: "🕷", col: 26, row: 11, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scorpion:", wire: "🦂", col: 33, row: 23, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crab:", wire: "🦀", col: 33, row: 21, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snake:", wire: "🐍", col: 13, row: 24, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":turtle:", wire: "🐢", col: 14, row: 4, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tropical_fish:", wire: "🐠", col: 14, row: 2, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fish:", wire: "🐟", col: 14, row: 1, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":blowfish:", wire: "🐡", col: 14, row: 3, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dolphin:", wire: "🐬", col: 14, row: 14, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":whale:", wire: "🐳", col: 14, row: 21, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":whale2:", wire: "🐋", col: 13, row: 22, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crocodile:", wire: "🐊", col: 13, row: 21, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":leopard:", wire: "🐆", col: 13, row: 17, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tiger2:", wire: "🐅", col: 13, row: 16, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":water_buffalo:", wire: "🐃", col: 13, row: 14, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ox:", wire: "🐂", col: 13, row: 13, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cow2:", wire: "🐄", col: 13, row: 15, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dromedary_camel:", wire: "🐪", col: 14, row: 12, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":camel:", wire: "🐫", col: 14, row: 13, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":elephant:", wire: "🐘", col: 13, row: 35, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":goat:", wire: "🐐", col: 13, row: 27, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ram:", wire: "🐏", col: 13, row: 26, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sheep:", wire: "🐑", col: 13, row: 28, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":racehorse:", wire: "🐎", col: 13, row: 25, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pig2:", wire: "🐖", col: 13, row: 33, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rat:", wire: "🐀", col: 13, row: 11, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mouse2:", wire: "🐁", col: 13, row: 12, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rooster:", wire: "🐓", col: 13, row: 30, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":turkey:", wire: "🦃", col: 33, row: 24, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dove_of_peace:", wire: "🕊", col: 25, row: 12, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dog2:", wire: "🐕", col: 13, row: 32, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":poodle:", wire: "🐩", col: 14, row: 11, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cat2:", wire: "🐈", col: 13, row: 19, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rabbit2:", wire: "🐇", col: 13, row: 18, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chipmunk:", wire: "🐿", col: 14, row: 33, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":feet:", wire: "🐾", col: 14, row: 32, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dragon:", wire: "🐉", col: 13, row: 20, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dragon_face:", wire: "🐲", col: 14, row: 20, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cactus:", wire: "🌵", col: 7, row: 32, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":christmas_tree:", wire: "🎄", col: 9, row: 29, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":evergreen_tree:", wire: "🌲", col: 7, row: 29, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":deciduous_tree:", wire: "🌳", col: 7, row: 30, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":palm_tree:", wire: "🌴", col: 7, row: 31, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":seedling:", wire: "🌱", col: 7, row: 28, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":herb:", wire: "🌿", col: 8, row: 1, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shamrock:", wire: "☘", col: 2, row: 10, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":four_leaf_clover:", wire: "🍀", col: 8, row: 2, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bamboo:", wire: "🎍", col: 10, row: 2, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tanabata_tree:", wire: "🎋", col: 9, row: 41, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":leaves:", wire: "🍃", col: 8, row: 5, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fallen_leaf:", wire: "🍂", col: 8, row: 4, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":maple_leaf:", wire: "🍁", col: 8, row: 3, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ear_of_rice:", wire: "🌾", col: 7, row: 41, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hibiscus:", wire: "🌺", col: 7, row: 37, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sunflower:", wire: "🌻", col: 7, row: 38, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rose:", wire: "🌹", col: 7, row: 36, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tulip:", wire: "🌷", col: 7, row: 34, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":blossom:", wire: "🌼", col: 7, row: 39, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cherry_blossom:", wire: "🌸", col: 7, row: 35, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bouquet:", wire: "💐", col: 20, row: 38, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mushroom:", wire: "🍄", col: 8, row: 6, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chestnut:", wire: "🌰", col: 7, row: 27, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":jack_o_lantern:", wire: "🎃", col: 9, row: 28, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shell:", wire: "🐚", col: 13, row: 37, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spider_web:", wire: "🕸", col: 26, row: 12, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":earth_americas:", wire: "🌎", col: 6, row: 36, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":earth_africa:", wire: "🌍", col: 6, row: 35, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":earth_asia:", wire: "🌏", col: 6, row: 37, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":full_moon:", wire: "🌕", col: 7, row: 2, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":waning_gibbous_moon:", wire: "🌖", col: 7, row: 3, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":last_quarter_moon:", wire: "🌗", col: 7, row: 4, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":waning_crescent_moon:", wire: "🌘", col: 7, row: 5, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":new_moon:", wire: "🌑", col: 6, row: 39, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":waxing_crescent_moon:", wire: "🌒", col: 6, row: 40, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":first_quarter_moon:", wire: "🌓", col: 6, row: 41, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":moon:", wire: "🌔", col: 7, row: 1, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":new_moon_with_face:", wire: "🌚", col: 7, row: 7, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":full_moon_with_face:", wire: "🌝", col: 7, row: 10, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":first_quarter_moon_with_face:", wire: "🌛", col: 7, row: 8, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":last_quarter_moon_with_face:", wire: "🌜", col: 7, row: 9, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sun_with_face:", wire: "🌞", col: 7, row: 11, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crescent_moon:", wire: "🌙", col: 7, row: 6, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":star:", wire: "⭐", col: 5, row: 25, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":star2:", wire: "🌟", col: 7, row: 12, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dizzy:", wire: "💫", col: 21, row: 29, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sparkles:", wire: "✨", col: 4, row: 40, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":comet:", wire: "☄", col: 2, row: 5, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sunny:", wire: "☀", col: 2, row: 1, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mostly_sunny:", wire: "🌤", col: 7, row: 15, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":partly_sunny:", wire: "⛅", col: 3, row: 22, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":barely_sunny:", wire: "🌥", col: 7, row: 16, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":partly_sunny_rain:", wire: "🌦", col: 7, row: 17, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cloud:", wire: "☁", col: 2, row: 2, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rain_cloud:", wire: "🌧", col: 7, row: 18, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":thunder_cloud_and_rain:", wire: "⛈", col: 3, row: 23, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lightning:", wire: "🌩", col: 7, row: 20, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":zap:", wire: "⚡", col: 3, row: 14, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fire:", wire: "🔥", col: 24, row: 27, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":boom:", wire: "💥", col: 21, row: 18, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snowflake:", wire: "❄", col: 5, row: 2, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snow_cloud:", wire: "🌨", col: 7, row: 19, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snowman_without_snow:", wire: "⛄", col: 3, row: 21, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snowman:", wire: "☃", col: 2, row: 4, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wind_blowing_face:", wire: "🌬", col: 7, row: 23, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dash:", wire: "💨", col: 21, row: 21, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tornado:", wire: "🌪", col: 7, row: 21, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fog:", wire: "🌫", col: 7, row: 22, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":umbrella:", wire: "☂", col: 2, row: 3, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":umbrella_with_rain_drops:", wire: "☔", col: 2, row: 8, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":droplet:", wire: "💧", col: 21, row: 20, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sweat_drops:", wire: "💦", col: 21, row: 19, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ocean:", wire: "🌊", col: 6, row: 32, category: 2, is_zalo_custom: false },
    ZaloEmojiItem { key: ":green_apple:", wire: "🍏", col: 8, row: 17, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":apple:", wire: "🍎", col: 8, row: 16, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pear:", wire: "🍐", col: 8, row: 18, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tangerine:", wire: "🍊", col: 8, row: 12, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lemon:", wire: "🍋", col: 8, row: 13, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":banana:", wire: "🍌", col: 8, row: 14, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":watermelon:", wire: "🍉", col: 8, row: 11, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":grapes:", wire: "🍇", col: 8, row: 9, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":strawberry:", wire: "🍓", col: 8, row: 21, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":melon:", wire: "🍈", col: 8, row: 10, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cherries:", wire: "🍒", col: 8, row: 20, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":peach:", wire: "🍑", col: 8, row: 19, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pineapple:", wire: "🍍", col: 8, row: 15, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tomato:", wire: "🍅", col: 8, row: 7, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eggplant:", wire: "🍆", col: 8, row: 8, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hot_pepper:", wire: "🌶", col: 7, row: 33, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":corn:", wire: "🌽", col: 7, row: 40, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sweet_potato:", wire: "🍠", col: 8, row: 34, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":honey_pot:", wire: "🍯", col: 9, row: 8, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bread:", wire: "🍞", col: 8, row: 32, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cheese_wedge:", wire: "🧀", col: 33, row: 26, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":poultry_leg:", wire: "🍗", col: 8, row: 25, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":meat_on_bone:", wire: "🍖", col: 8, row: 24, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fried_shrimp:", wire: "🍤", col: 8, row: 38, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":egg:", wire: "🥚", col: 9, row: 12, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hamburger:", wire: "🍔", col: 8, row: 22, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fries:", wire: "🍟", col: 8, row: 33, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hotdog:", wire: "🌭", col: 7, row: 24, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pizza:", wire: "🍕", col: 8, row: 23, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spaghetti:", wire: "🍝", col: 8, row: 31, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":taco:", wire: "🌮", col: 7, row: 25, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":burrito:", wire: "🌯", col: 7, row: 26, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ramen:", wire: "🍜", col: 8, row: 30, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stew:", wire: "🍲", col: 9, row: 11, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fish_cake:", wire: "🍥", col: 8, row: 39, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sushi:", wire: "🍣", col: 8, row: 37, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bento:", wire: "🍱", col: 9, row: 10, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":curry:", wire: "🍛", col: 8, row: 29, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rice_ball:", wire: "🍙", col: 8, row: 27, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rice:", wire: "🍚", col: 8, row: 28, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rice_cracker:", wire: "🍘", col: 8, row: 26, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":oden:", wire: "🍢", col: 8, row: 36, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dango:", wire: "🍡", col: 8, row: 35, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shaved_ice:", wire: "🍧", col: 8, row: 41, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ice_cream:", wire: "🍨", col: 9, row: 1, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":icecream:", wire: "🍦", col: 8, row: 40, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cake:", wire: "🍰", col: 9, row: 9, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":birthday:", wire: "🎂", col: 9, row: 27, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":custard:", wire: "🍮", col: 9, row: 7, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":candy:", wire: "🍬", col: 9, row: 5, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lollipop:", wire: "🍭", col: 9, row: 6, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chocolate_bar:", wire: "🍫", col: 9, row: 4, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":popcorn:", wire: "🍿", col: 9, row: 24, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":doughnut:", wire: "🍩", col: 9, row: 2, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cookie:", wire: "🍪", col: 9, row: 3, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":beer:", wire: "🍺", col: 9, row: 19, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":beers:", wire: "🍻", col: 9, row: 20, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wine_glass:", wire: "🍷", col: 9, row: 16, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cocktail:", wire: "🍸", col: 9, row: 17, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tropical_drink:", wire: "🍹", col: 9, row: 18, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":champagne:", wire: "🍾", col: 9, row: 23, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sake:", wire: "🍶", col: 9, row: 15, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tea:", wire: "🍵", col: 9, row: 14, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":coffee:", wire: "☕", col: 2, row: 9, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":baby_bottle:", wire: "🍼", col: 9, row: 21, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fork_and_knife:", wire: "🍴", col: 9, row: 13, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":knife_fork_plate:", wire: "🍽", col: 9, row: 22, category: 3, is_zalo_custom: false },
    ZaloEmojiItem { key: ":soccer:", wire: "⚽", col: 3, row: 19, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":basketball:", wire: "🏀", col: 11, row: 7, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":football:", wire: "🏈", col: 11, row: 30, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":baseball:", wire: "⚾", col: 3, row: 20, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tennis:", wire: "🎾", col: 11, row: 5, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":volleyball:", wire: "🏐", col: 12, row: 7, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rugby_football:", wire: "🏉", col: 11, row: 31, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":8ball:", wire: "🎱", col: 10, row: 33, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":golf:", wire: "⛳", col: 3, row: 34, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":golfer:", wire: "🏌", col: 12, row: 3, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":table_tennis_paddle_and_ball:", wire: "🏓", col: 12, row: 10, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":badminton_racquet_and_shuttlecock:", wire: "🏸", col: 13, row: 3, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ice_hockey_stick_and_puck:", wire: "🏒", col: 12, row: 9, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":field_hockey_stick_and_ball:", wire: "🏑", col: 12, row: 8, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cricket_bat_and_ball:", wire: "🏏", col: 12, row: 6, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ski:", wire: "🎿", col: 11, row: 6, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":skier:", wire: "⛷", col: 3, row: 37, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snowboarder:", wire: "🏂", col: 11, row: 9, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ice_skate:", wire: "⛸", col: 3, row: 38, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bow_and_arrow:", wire: "🏹", col: 13, row: 4, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fishing_pole_and_fish:", wire: "🎣", col: 10, row: 19, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rowboat:", wire: "🚣", col: 31, row: 12, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":swimmer:", wire: "🏊", col: 11, row: 32, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":surfer:", wire: "🏄", col: 11, row: 16, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bath:", wire: "🛀", col: 32, row: 20, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":person_with_ball:", wire: "⛹", col: 3, row: 39, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":weight_lifter:", wire: "🏋", col: 11, row: 38, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bicyclist:", wire: "🚴", col: 31, row: 34, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mountain_bicyclist:", wire: "🚵", col: 31, row: 40, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":horse_racing:", wire: "🏇", col: 11, row: 24, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":man_in_business_suit_levitating:", wire: "🕴", col: 26, row: 3, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":trophy:", wire: "🏆", col: 11, row: 23, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":running_shirt_with_sash:", wire: "🎽", col: 11, row: 4, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sports_medal:", wire: "🏅", col: 11, row: 22, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":medal:", wire: "🎖", col: 10, row: 9, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":reminder_ribbon:", wire: "🎗", col: 10, row: 10, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rosette:", wire: "🏵", col: 13, row: 1, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ticket:", wire: "🎫", col: 10, row: 27, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":admission_tickets:", wire: "🎟", col: 10, row: 15, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":performing_arts:", wire: "🎭", col: 10, row: 29, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":art:", wire: "🎨", col: 10, row: 24, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":circus_tent:", wire: "🎪", col: 10, row: 26, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":microphone:", wire: "🎤", col: 10, row: 20, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":headphones:", wire: "🎧", col: 10, row: 23, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":musical_score:", wire: "🎼", col: 11, row: 3, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":musical_keyboard:", wire: "🎹", col: 10, row: 41, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":saxophone:", wire: "🎷", col: 10, row: 39, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":trumpet:", wire: "🎺", col: 11, row: 1, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":guitar:", wire: "🎸", col: 10, row: 40, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":violin:", wire: "🎻", col: 11, row: 2, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clapper:", wire: "🎬", col: 10, row: 28, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":video_game:", wire: "🎮", col: 10, row: 30, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":space_invader:", wire: "👾", col: 19, row: 31, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dart:", wire: "🎯", col: 10, row: 31, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":game_die:", wire: "🎲", col: 10, row: 34, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":slot_machine:", wire: "🎰", col: 10, row: 32, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bowling:", wire: "🎳", col: 10, row: 35, category: 4, is_zalo_custom: false },
    ZaloEmojiItem { key: ":car:", wire: "🚗", col: 30, row: 41, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":taxi:", wire: "🚕", col: 30, row: 39, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":blue_car:", wire: "🚙", col: 31, row: 2, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bus:", wire: "🚌", col: 30, row: 30, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":trolleybus:", wire: "🚎", col: 30, row: 32, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":racing_car:", wire: "🏎", col: 12, row: 5, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":police_car:", wire: "🚓", col: 30, row: 37, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ambulance:", wire: "🚑", col: 30, row: 35, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fire_engine:", wire: "🚒", col: 30, row: 36, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":minibus:", wire: "🚐", col: 30, row: 34, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":truck:", wire: "🚚", col: 31, row: 3, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":articulated_lorry:", wire: "🚛", col: 31, row: 4, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tractor:", wire: "🚜", col: 31, row: 5, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":racing_motorcycle:", wire: "🏍", col: 12, row: 4, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bike:", wire: "🚲", col: 31, row: 32, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rotating_light:", wire: "🚨", col: 31, row: 22, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":oncoming_police_car:", wire: "🚔", col: 30, row: 38, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":oncoming_bus:", wire: "🚍", col: 30, row: 31, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":oncoming_automobile:", wire: "🚘", col: 31, row: 1, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":oncoming_taxi:", wire: "🚖", col: 30, row: 40, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":aerial_tramway:", wire: "🚡", col: 31, row: 10, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mountain_cableway:", wire: "🚠", col: 31, row: 9, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":suspension_railway:", wire: "🚟", col: 31, row: 8, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":railway_car:", wire: "🚃", col: 30, row: 21, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":train:", wire: "🚋", col: 30, row: 29, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":monorail:", wire: "🚝", col: 31, row: 6, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bullettrain_side:", wire: "🚄", col: 30, row: 22, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bullettrain_front:", wire: "🚅", col: 30, row: 23, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":light_rail:", wire: "🚈", col: 30, row: 26, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mountain_railway:", wire: "🚞", col: 31, row: 7, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":steam_locomotive:", wire: "🚂", col: 30, row: 20, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":train2:", wire: "🚆", col: 30, row: 24, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":metro:", wire: "🚇", col: 30, row: 25, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tram:", wire: "🚊", col: 30, row: 28, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":station:", wire: "🚉", col: 30, row: 27, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":helicopter:", wire: "🚁", col: 30, row: 19, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":small_airplane:", wire: "🛩", col: 33, row: 2, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":airplane:", wire: "✈", col: 4, row: 8, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":airplane_departure:", wire: "🛫", col: 33, row: 3, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":airplane_arriving:", wire: "🛬", col: 33, row: 4, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":boat:", wire: "⛵", col: 3, row: 36, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":motor_boat:", wire: "🛥", col: 33, row: 1, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":speedboat:", wire: "🚤", col: 31, row: 18, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ferry:", wire: "⛴", col: 3, row: 35, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":passenger_ship:", wire: "🛳", col: 33, row: 6, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rocket:", wire: "🚀", col: 30, row: 18, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":satellite:", wire: "🛰", col: 33, row: 5, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":seat:", wire: "💺", col: 22, row: 3, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":anchor:", wire: "⚓", col: 3, row: 6, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":construction:", wire: "🚧", col: 31, row: 21, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fuelpump:", wire: "⛽", col: 4, row: 5, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":busstop:", wire: "🚏", col: 30, row: 33, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":vertical_traffic_light:", wire: "🚦", col: 31, row: 20, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":traffic_light:", wire: "🚥", col: 31, row: 19, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":checkered_flag:", wire: "🏁", col: 11, row: 8, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ship:", wire: "🚢", col: 31, row: 11, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ferris_wheel:", wire: "🎡", col: 10, row: 17, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":roller_coaster:", wire: "🎢", col: 10, row: 18, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":carousel_horse:", wire: "🎠", col: 10, row: 16, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":building_construction:", wire: "🏗", col: 12, row: 14, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":foggy:", wire: "🌁", col: 6, row: 23, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tokyo_tower:", wire: "🗼", col: 27, row: 17, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":factory:", wire: "🏭", col: 12, row: 36, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fountain:", wire: "⛲", col: 3, row: 33, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rice_scene:", wire: "🎑", col: 10, row: 6, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mountain:", wire: "⛰", col: 3, row: 31, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":snow_capped_mountain:", wire: "🏔", col: 12, row: 11, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mount_fuji:", wire: "🗻", col: 27, row: 16, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":volcano:", wire: "🌋", col: 6, row: 33, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":japan:", wire: "🗾", col: 27, row: 19, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":camping:", wire: "🏕", col: 12, row: 12, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tent:", wire: "⛺", col: 4, row: 4, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":national_park:", wire: "🏞", col: 12, row: 21, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":motorway:", wire: "🛣", col: 32, row: 40, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":railway_track:", wire: "🛤", col: 32, row: 41, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sunrise:", wire: "🌅", col: 6, row: 27, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sunrise_over_mountains:", wire: "🌄", col: 6, row: 26, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":desert:", wire: "🏜", col: 12, row: 19, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":beach_with_umbrella:", wire: "🏖", col: 12, row: 13, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":desert_island:", wire: "🏝", col: 12, row: 20, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":city_sunrise:", wire: "🌇", col: 6, row: 29, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":city_sunset:", wire: "🌆", col: 6, row: 28, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cityscape:", wire: "🏙", col: 12, row: 16, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":night_with_stars:", wire: "🌃", col: 6, row: 25, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bridge_at_night:", wire: "🌉", col: 6, row: 31, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":milky_way:", wire: "🌌", col: 6, row: 34, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stars:", wire: "🌠", col: 7, row: 13, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sparkler:", wire: "🎇", col: 9, row: 37, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fireworks:", wire: "🎆", col: 9, row: 36, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rainbow:", wire: "🌈", col: 6, row: 30, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":house_buildings:", wire: "🏘", col: 12, row: 15, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":european_castle:", wire: "🏰", col: 12, row: 39, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":japanese_castle:", wire: "🏯", col: 12, row: 38, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stadium:", wire: "🏟", col: 12, row: 22, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":statue_of_liberty:", wire: "🗽", col: 27, row: 18, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":house:", wire: "🏠", col: 12, row: 23, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":house_with_garden:", wire: "🏡", col: 12, row: 24, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":derelict_house_building:", wire: "🏚", col: 12, row: 17, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":office:", wire: "🏢", col: 12, row: 25, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":department_store:", wire: "🏬", col: 12, row: 35, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":post_office:", wire: "🏣", col: 12, row: 26, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":european_post_office:", wire: "🏤", col: 12, row: 27, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hospital:", wire: "🏥", col: 12, row: 28, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bank:", wire: "🏦", col: 12, row: 29, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hotel:", wire: "🏨", col: 12, row: 31, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":convenience_store:", wire: "🏪", col: 12, row: 33, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":school:", wire: "🏫", col: 12, row: 34, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":love_hotel:", wire: "🏩", col: 12, row: 32, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wedding:", wire: "💒", col: 20, row: 40, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":classical_building:", wire: "🏛", col: 12, row: 18, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":church:", wire: "⛪", col: 3, row: 30, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mosque:", wire: "🕌", col: 25, row: 14, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":synagogue:", wire: "🕍", col: 25, row: 15, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":kaaba:", wire: "🕋", col: 25, row: 13, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shinto_shrine:", wire: "⛩", col: 3, row: 29, category: 5, is_zalo_custom: false },
    ZaloEmojiItem { key: ":watch:", wire: "⌚", col: 1, row: 15, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":iphone:", wire: "📱", col: 23, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":calling:", wire: "📲", col: 23, row: 18, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":computer:", wire: "💻", col: 22, row: 4, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":keyboard:", wire: "⌨", col: 1, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":desktop_computer:", wire: "🖥", col: 26, row: 37, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":printer:", wire: "🖨", col: 26, row: 38, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":three_button_mouse:", wire: "🖱", col: 26, row: 39, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":trackball:", wire: "🖲", col: 26, row: 40, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":joystick:", wire: "🕹", col: 26, row: 13, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":compression:", wire: "🗜", col: 27, row: 7, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":minidisc:", wire: "💽", col: 22, row: 6, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":floppy_disk:", wire: "💾", col: 22, row: 7, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cd:", wire: "💿", col: 22, row: 8, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dvd:", wire: "📀", col: 22, row: 9, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":vhs:", wire: "📼", col: 23, row: 28, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":camera:", wire: "📷", col: 23, row: 23, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":camera_with_flash:", wire: "📸", col: 23, row: 24, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":video_camera:", wire: "📹", col: 23, row: 25, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":movie_camera:", wire: "🎥", col: 10, row: 21, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":film_projector:", wire: "📽", col: 23, row: 29, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":film_frames:", wire: "🎞", col: 10, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":telephone_receiver:", wire: "📞", col: 22, row: 39, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":phone:", wire: "☎", col: 2, row: 6, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pager:", wire: "📟", col: 22, row: 40, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fax:", wire: "📠", col: 22, row: 41, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tv:", wire: "📺", col: 23, row: 26, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":radio:", wire: "📻", col: 23, row: 27, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":studio_microphone:", wire: "🎙", col: 10, row: 11, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":level_slider:", wire: "🎚", col: 10, row: 12, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":control_knobs:", wire: "🎛", col: 10, row: 13, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":stopwatch:", wire: "⏱", col: 1, row: 27, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":timer_clock:", wire: "⏲", col: 1, row: 28, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":alarm_clock:", wire: "⏰", col: 1, row: 26, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mantelpiece_clock:", wire: "🕰", col: 26, row: 1, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hourglass_flowing_sand:", wire: "⏳", col: 1, row: 29, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hourglass:", wire: "⌛", col: 1, row: 16, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":satellite_antenna:", wire: "📡", col: 23, row: 1, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":battery:", wire: "🔋", col: 24, row: 1, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":electric_plug:", wire: "🔌", col: 24, row: 2, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bulb:", wire: "💡", col: 21, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flashlight:", wire: "🔦", col: 24, row: 28, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":candle:", wire: "🕯", col: 25, row: 41, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wastebasket:", wire: "🗑", col: 27, row: 4, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":oil_drum:", wire: "🛢", col: 32, row: 39, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":money_with_wings:", wire: "💸", col: 22, row: 1, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dollar:", wire: "💵", col: 21, row: 39, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":yen:", wire: "💴", col: 21, row: 38, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":euro:", wire: "💶", col: 21, row: 40, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pound:", wire: "💷", col: 21, row: 41, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":moneybag:", wire: "💰", col: 21, row: 34, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":credit_card:", wire: "💳", col: 21, row: 37, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":gem:", wire: "💎", col: 20, row: 36, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scales:", wire: "⚖", col: 3, row: 8, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wrench:", wire: "🔧", col: 24, row: 29, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hammer:", wire: "🔨", col: 24, row: 30, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hammer_and_pick:", wire: "⚒", col: 3, row: 5, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hammer_and_wrench:", wire: "🛠", col: 32, row: 37, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pick:", wire: "⛏", col: 3, row: 25, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":nut_and_bolt:", wire: "🔩", col: 24, row: 31, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":gear:", wire: "⚙", col: 3, row: 10, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chains:", wire: "⛓", col: 3, row: 27, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":gun:", wire: "🔫", col: 24, row: 33, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bomb:", wire: "💣", col: 21, row: 16, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hocho:", wire: "🔪", col: 24, row: 32, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dagger_knife:", wire: "🗡", col: 27, row: 10, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crossed_swords:", wire: "⚔", col: 3, row: 7, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shield:", wire: "🛡", col: 32, row: 38, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":smoking:", wire: "🚬", col: 31, row: 26, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":skull_and_crossbones:", wire: "☠", col: 2, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":coffin:", wire: "⚰", col: 3, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":funeral_urn:", wire: "⚱", col: 3, row: 18, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":amphora:", wire: "🏺", col: 13, row: 5, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crystal_ball:", wire: "🔮", col: 24, row: 36, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":prayer_beads:", wire: "📿", col: 23, row: 30, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":barber:", wire: "💈", col: 20, row: 30, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":alembic:", wire: "⚗", col: 3, row: 9, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":telescope:", wire: "🔭", col: 24, row: 35, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":microscope:", wire: "🔬", col: 24, row: 34, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hole:", wire: "🕳", col: 26, row: 2, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pill:", wire: "💊", col: 20, row: 32, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":syringe:", wire: "💉", col: 20, row: 31, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":thermometer:", wire: "🌡", col: 7, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":label:", wire: "🏷", col: 13, row: 2, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bookmark:", wire: "🔖", col: 24, row: 12, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":toilet:", wire: "🚽", col: 32, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shower:", wire: "🚿", col: 32, row: 19, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bathtub:", wire: "🛁", col: 32, row: 26, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":key:", wire: "🔑", col: 24, row: 7, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":old_key:", wire: "🗝", col: 27, row: 8, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":couch_and_lamp:", wire: "🛋", col: 32, row: 31, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sleeping_accommodation:", wire: "🛌", col: 32, row: 32, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bed:", wire: "🛏", col: 32, row: 35, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":door:", wire: "🚪", col: 31, row: 24, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bellhop_bell:", wire: "🛎", col: 32, row: 34, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":frame_with_picture:", wire: "🖼", col: 26, row: 41, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":world_map:", wire: "🗺", col: 27, row: 15, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":umbrella_on_ground:", wire: "⛱", col: 3, row: 32, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":moyai:", wire: "🗿", col: 27, row: 20, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":shopping_bags:", wire: "🛍", col: 32, row: 33, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":balloon:", wire: "🎈", col: 9, row: 38, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flags:", wire: "🎏", col: 10, row: 4, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ribbon:", wire: "🎀", col: 9, row: 25, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":gift:", wire: "🎁", col: 9, row: 26, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":confetti_ball:", wire: "🎊", col: 9, row: 40, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tada:", wire: "🎉", col: 9, row: 39, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":dolls:", wire: "🎎", col: 10, row: 3, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wind_chime:", wire: "🎐", col: 10, row: 5, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":crossed_flags:", wire: "🎌", col: 10, row: 1, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":izakaya_lantern:", wire: "🏮", col: 12, row: 37, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":email:", wire: "✉", col: 4, row: 9, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":envelope_with_arrow:", wire: "📩", col: 23, row: 9, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":incoming_envelope:", wire: "📨", col: 23, row: 8, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":e-mail:", wire: "📧", col: 23, row: 7, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":love_letter:", wire: "💌", col: 20, row: 34, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":postbox:", wire: "📮", col: 23, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mailbox_closed:", wire: "📪", col: 23, row: 10, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mailbox:", wire: "📫", col: 23, row: 11, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mailbox_with_mail:", wire: "📬", col: 23, row: 12, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mailbox_with_no_mail:", wire: "📭", col: 23, row: 13, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":package:", wire: "📦", col: 23, row: 6, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":postal_horn:", wire: "📯", col: 23, row: 15, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":inbox_tray:", wire: "📥", col: 23, row: 5, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":outbox_tray:", wire: "📤", col: 23, row: 4, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scroll:", wire: "📜", col: 22, row: 37, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":page_with_curl:", wire: "📃", col: 22, row: 12, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bookmark_tabs:", wire: "📑", col: 22, row: 26, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bar_chart:", wire: "📊", col: 22, row: 19, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chart_with_upwards_trend:", wire: "📈", col: 22, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chart_with_downwards_trend:", wire: "📉", col: 22, row: 18, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":page_facing_up:", wire: "📄", col: 22, row: 13, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":date:", wire: "📅", col: 22, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":calendar:", wire: "📆", col: 22, row: 15, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spiral_calendar_pad:", wire: "🗓", col: 27, row: 6, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":card_index:", wire: "📇", col: 22, row: 16, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":card_file_box:", wire: "🗃", col: 27, row: 2, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ballot_box_with_ballot:", wire: "🗳", col: 27, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":file_cabinet:", wire: "🗄", col: 27, row: 3, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clipboard:", wire: "📋", col: 22, row: 20, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spiral_note_pad:", wire: "🗒", col: 27, row: 5, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":file_folder:", wire: "📁", col: 22, row: 10, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":open_file_folder:", wire: "📂", col: 22, row: 11, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":card_index_dividers:", wire: "🗂", col: 27, row: 1, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rolled_up_newspaper:", wire: "🗞", col: 27, row: 9, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":newspaper:", wire: "📰", col: 23, row: 16, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":notebook:", wire: "📓", col: 22, row: 28, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":closed_book:", wire: "📕", col: 22, row: 30, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":green_book:", wire: "📗", col: 22, row: 32, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":blue_book:", wire: "📘", col: 22, row: 33, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":orange_book:", wire: "📙", col: 22, row: 34, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":notebook_with_decorative_cover:", wire: "📔", col: 22, row: 29, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ledger:", wire: "📒", col: 22, row: 27, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":books:", wire: "📚", col: 22, row: 35, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":book:", wire: "📖", col: 22, row: 31, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":link:", wire: "🔗", col: 24, row: 13, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":paperclip:", wire: "📎", col: 22, row: 23, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":linked_paperclips:", wire: "🖇", col: 26, row: 14, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scissors:", wire: "✂", col: 4, row: 6, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":triangular_ruler:", wire: "📐", col: 22, row: 25, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":straight_ruler:", wire: "📏", col: 22, row: 24, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pushpin:", wire: "📌", col: 22, row: 21, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":round_pushpin:", wire: "📍", col: 22, row: 22, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":triangular_flag_on_post:", wire: "🚩", col: 31, row: 23, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":waving_white_flag:", wire: "🏳", col: 12, row: 40, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":waving_black_flag:", wire: "🏴", col: 12, row: 41, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":closed_lock_with_key:", wire: "🔐", col: 24, row: 6, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lock:", wire: "🔒", col: 24, row: 8, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":unlock:", wire: "🔓", col: 24, row: 9, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lock_with_ink_pen:", wire: "🔏", col: 24, row: 5, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lower_left_ballpoint_pen:", wire: "🖊", col: 26, row: 15, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lower_left_fountain_pen:", wire: "🖋", col: 26, row: 16, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_nib:", wire: "✒", col: 4, row: 35, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":memo:", wire: "📝", col: 22, row: 38, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pencil2:", wire: "✏", col: 4, row: 34, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lower_left_crayon:", wire: "🖍", col: 26, row: 18, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":lower_left_paintbrush:", wire: "🖌", col: 26, row: 17, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mag:", wire: "🔍", col: 24, row: 3, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mag_right:", wire: "🔎", col: 24, row: 4, category: 6, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heart:", wire: "❤", col: 5, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":yellow_heart:", wire: "💛", col: 21, row: 8, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":green_heart:", wire: "💚", col: 21, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":blue_heart:", wire: "💙", col: 21, row: 6, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":purple_heart:", wire: "💜", col: 21, row: 9, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":broken_heart:", wire: "💔", col: 21, row: 1, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_heart_exclamation_mark_ornament:", wire: "❣", col: 5, row: 10, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":two_hearts:", wire: "💕", col: 21, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":revolving_hearts:", wire: "💞", col: 21, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heartbeat:", wire: "💓", col: 20, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heartpulse:", wire: "💗", col: 21, row: 4, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sparkling_heart:", wire: "💖", col: 21, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cupid:", wire: "💘", col: 21, row: 5, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":gift_heart:", wire: "💝", col: 21, row: 10, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heart_decoration:", wire: "💟", col: 21, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":peace_symbol:", wire: "☮", col: 2, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":latin_cross:", wire: "✝", col: 4, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":star_and_crescent:", wire: "☪", col: 2, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":om_symbol:", wire: "🕉", col: 25, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wheel_of_dharma:", wire: "☸", col: 2, row: 24, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":star_of_david:", wire: "✡", col: 4, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":six_pointed_star:", wire: "🔯", col: 24, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":menorah_with_nine_branches:", wire: "🕎", col: 25, row: 16, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":yin_yang:", wire: "☯", col: 2, row: 23, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":orthodox_cross:", wire: "☦", col: 2, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":place_of_worship:", wire: "🛐", col: 32, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ophiuchus:", wire: "⛎", col: 3, row: 24, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":aries:", wire: "♈", col: 2, row: 27, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":taurus:", wire: "♉", col: 2, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":gemini:", wire: "♊", col: 2, row: 29, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cancer:", wire: "♋", col: 2, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":leo:", wire: "♌", col: 2, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":virgo:", wire: "♍", col: 2, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":libra:", wire: "♎", col: 2, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":scorpius:", wire: "♏", col: 2, row: 34, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sagittarius:", wire: "♐", col: 2, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":capricorn:", wire: "♑", col: 2, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":aquarius:", wire: "♒", col: 2, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":pisces:", wire: "♓", col: 2, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":id:", wire: "🆔", col: 5, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":atom_symbol:", wire: "⚛", col: 3, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u7a7a:", wire: "🈳", col: 6, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u5272:", wire: "🈹", col: 6, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":radioactive_sign:", wire: "☢", col: 2, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":biohazard_sign:", wire: "☣", col: 2, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mobile_phone_off:", wire: "📴", col: 23, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":vibration_mode:", wire: "📳", col: 23, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u6709:", wire: "🈶", col: 6, row: 15, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u7121:", wire: "🈚", col: 6, row: 9, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u7533:", wire: "🈸", col: 6, row: 17, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u55b6:", wire: "🈺", col: 6, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u6708:", wire: "🈷", col: 6, row: 16, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eight_pointed_black_star:", wire: "✴", col: 5, row: 1, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":vs:", wire: "🆚", col: 6, row: 6, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":accept:", wire: "🉑", col: 6, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_flower:", wire: "💮", col: 21, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ideograph_advantage:", wire: "🉐", col: 6, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":secret:", wire: "㊙", col: 5, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":congratulations:", wire: "㊗", col: 5, row: 29, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u5408:", wire: "🈴", col: 6, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u6e80:", wire: "🈵", col: 6, row: 14, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u7981:", wire: "🈲", col: 6, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":a:", wire: "🅰", col: 5, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":b:", wire: "🅱", col: 5, row: 34, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ab:", wire: "🆎", col: 5, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cl:", wire: "🆑", col: 5, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":o2:", wire: "🅾", col: 5, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sos:", wire: "🆘", col: 6, row: 4, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_entry:", wire: "⛔", col: 3, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":name_badge:", wire: "📛", col: 22, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_entry_sign:", wire: "🚫", col: 31, row: 25, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":x:", wire: "❌", col: 5, row: 4, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":o:", wire: "⭕", col: 5, row: 26, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":anger:", wire: "💢", col: 21, row: 15, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hotsprings:", wire: "♨", col: 3, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_pedestrians:", wire: "🚷", col: 32, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":do_not_litter:", wire: "🚯", col: 31, row: 29, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_bicycles:", wire: "🚳", col: 31, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":non-potable_water:", wire: "🚱", col: 31, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":underage:", wire: "🔞", col: 24, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_mobile_phones:", wire: "📵", col: 23, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":exclamation:", wire: "❗", col: 5, row: 9, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":grey_exclamation:", wire: "❕", col: 5, row: 8, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":question:", wire: "❓", col: 5, row: 6, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":grey_question:", wire: "❔", col: 5, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bangbang:", wire: "‼", col: 1, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":interrobang:", wire: "⁉", col: 1, row: 4, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":100:", wire: "💯", col: 21, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":low_brightness:", wire: "🔅", col: 23, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":high_brightness:", wire: "🔆", col: 23, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":trident:", wire: "🔱", col: 24, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fleur_de_lis:", wire: "⚜", col: 3, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":part_alternation_mark:", wire: "〽", col: 5, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":warning:", wire: "⚠", col: 3, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":children_crossing:", wire: "🚸", col: 32, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":beginner:", wire: "🔰", col: 24, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":recycle:", wire: "♻", col: 3, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":u6307:", wire: "🈯", col: 6, row: 10, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":chart:", wire: "💹", col: 22, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sparkle:", wire: "❇", col: 5, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eight_spoked_asterisk:", wire: "✳", col: 4, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eject:", wire: "⏏", col: 1, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":negative_squared_cross_mark:", wire: "❎", col: 5, row: 5, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_check_mark:", wire: "✅", col: 4, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":diamond_shape_with_a_dot_inside:", wire: "💠", col: 21, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cyclone:", wire: "🌀", col: 6, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":loop:", wire: "➿", col: 5, row: 17, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":globe_with_meridians:", wire: "🌐", col: 6, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":m:", wire: "Ⓜ", col: 1, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":atm:", wire: "🏧", col: 12, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sa:", wire: "🈂", col: 6, row: 8, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":passport_control:", wire: "🛂", col: 32, row: 27, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":customs:", wire: "🛃", col: 32, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":baggage_claim:", wire: "🛄", col: 32, row: 29, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":left_luggage:", wire: "🛅", col: 32, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wheelchair:", wire: "♿", col: 3, row: 4, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_smoking:", wire: "🚭", col: 31, row: 27, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wc:", wire: "🚾", col: 32, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":parking:", wire: "🅿", col: 5, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":potable_water:", wire: "🚰", col: 31, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mens:", wire: "🚹", col: 32, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":womens:", wire: "🚺", col: 32, row: 14, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":baby_symbol:", wire: "🚼", col: 32, row: 16, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":restroom:", wire: "🚻", col: 32, row: 15, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":put_litter_in_its_place:", wire: "🚮", col: 31, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cinema:", wire: "🎦", col: 10, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":signal_strength:", wire: "📶", col: 23, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":koko:", wire: "🈁", col: 6, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ng:", wire: "🆖", col: 6, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ok:", wire: "🆗", col: 6, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":up:", wire: "🆙", col: 6, row: 5, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":cool:", wire: "🆒", col: 5, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":new:", wire: "🆕", col: 6, row: 1, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":free:", wire: "🆓", col: 5, row: 40, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":zero:", wire: "0\u{FE0F}\u{20E3}", col: 33, row: 29, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":one:", wire: "1\u{FE0F}\u{20E3}", col: 33, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":two:", wire: "2\u{FE0F}\u{20E3}", col: 33, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":three:", wire: "3\u{FE0F}\u{20E3}", col: 33, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":four:", wire: "4\u{FE0F}\u{20E3}", col: 33, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":five:", wire: "5\u{FE0F}\u{20E3}", col: 33, row: 34, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":six:", wire: "6\u{FE0F}\u{20E3}", col: 33, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":seven:", wire: "7\u{FE0F}\u{20E3}", col: 33, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":eight:", wire: "8\u{FE0F}\u{20E3}", col: 33, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":nine:", wire: "9\u{FE0F}\u{20E3}", col: 33, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":keycap_ten:", wire: "🔟", col: 24, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":keycap_star:", wire: "*\u{FE0F}\u{20E3}", col: 33, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":1234:", wire: "🔢", col: 24, row: 24, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_forward:", wire: "▶", col: 1, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":double_vertical_bar:", wire: "⏸", col: 1, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_right_pointing_triangle_with_double_vertical_bar:", wire: "⏯", col: 1, row: 25, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_square_for_stop:", wire: "⏹", col: 1, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_circle_for_record:", wire: "⏺", col: 1, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_right_pointing_double_triangle_with_vertical_bar:", wire: "⏭", col: 1, row: 23, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_left_pointing_double_triangle_with_vertical_bar:", wire: "⏮", col: 1, row: 24, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":fast_forward:", wire: "⏩", col: 1, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":rewind:", wire: "⏪", col: 1, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":twisted_rightwards_arrows:", wire: "🔀", col: 23, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":repeat:", wire: "🔁", col: 23, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":repeat_one:", wire: "🔂", col: 23, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_backward:", wire: "◀", col: 1, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_up_small:", wire: "🔼", col: 25, row: 9, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_down_small:", wire: "🔽", col: 25, row: 10, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_double_up:", wire: "⏫", col: 1, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_double_down:", wire: "⏬", col: 1, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_right:", wire: "➡", col: 5, row: 15, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_left:", wire: "⬅", col: 5, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_up:", wire: "⬆", col: 5, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_down:", wire: "⬇", col: 5, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_upper_right:", wire: "↗", col: 1, row: 10, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_lower_right:", wire: "↘", col: 1, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_lower_left:", wire: "↙", col: 1, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_upper_left:", wire: "↖", col: 1, row: 9, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_up_down:", wire: "↕", col: 1, row: 8, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":left_right_arrow:", wire: "↔", col: 1, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrows_counterclockwise:", wire: "🔄", col: 23, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_right_hook:", wire: "↪", col: 1, row: 14, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":leftwards_arrow_with_hook:", wire: "↩", col: 1, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_heading_up:", wire: "⤴", col: 5, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrow_heading_down:", wire: "⤵", col: 5, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hash:", wire: "#\u{FE0F}\u{20E3}", col: 33, row: 27, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":information_source:", wire: "ℹ", col: 1, row: 6, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":abc:", wire: "🔤", col: 24, row: 26, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":abcd:", wire: "🔡", col: 24, row: 23, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":capital_abcd:", wire: "🔠", col: 24, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":symbols:", wire: "🔣", col: 24, row: 25, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":musical_note:", wire: "🎵", col: 10, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":notes:", wire: "🎶", col: 10, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":wavy_dash:", wire: "〰", col: 5, row: 27, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":curly_loop:", wire: "➰", col: 5, row: 16, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_check_mark:", wire: "✔", col: 4, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":arrows_clockwise:", wire: "🔃", col: 23, row: 34, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_plus_sign:", wire: "➕", col: 5, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_minus_sign:", wire: "➖", col: 5, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_division_sign:", wire: "➗", col: 5, row: 14, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_multiplication_x:", wire: "✖", col: 4, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":heavy_dollar_sign:", wire: "💲", col: 21, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":currency_exchange:", wire: "💱", col: 21, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":copyright:", wire: "©", col: 1, row: 1, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":registered:", wire: "®", col: 1, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":tm:", wire: "™", col: 1, row: 5, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":end:", wire: "🔚", col: 24, row: 16, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":back:", wire: "🔙", col: 24, row: 15, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":on:", wire: "🔛", col: 24, row: 17, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":top:", wire: "🔝", col: 24, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":soon:", wire: "🔜", col: 24, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":ballot_box_with_check:", wire: "☑", col: 2, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":radio_button:", wire: "🔘", col: 24, row: 14, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_circle:", wire: "⚪", col: 3, row: 15, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_circle:", wire: "⚫", col: 3, row: 16, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":red_circle:", wire: "🔴", col: 25, row: 1, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":large_blue_circle:", wire: "🔵", col: 25, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":small_orange_diamond:", wire: "🔸", col: 25, row: 5, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":small_blue_diamond:", wire: "🔹", col: 25, row: 6, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":large_orange_diamond:", wire: "🔶", col: 25, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":large_blue_diamond:", wire: "🔷", col: 25, row: 4, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":small_red_triangle:", wire: "🔺", col: 25, row: 7, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_small_square:", wire: "▪", col: 1, row: 34, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_small_square:", wire: "▫", col: 1, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_large_square:", wire: "⬛", col: 5, row: 23, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_large_square:", wire: "⬜", col: 5, row: 24, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":small_red_triangle_down:", wire: "🔻", col: 25, row: 8, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_medium_square:", wire: "◼", col: 1, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_medium_square:", wire: "◻", col: 1, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_medium_small_square:", wire: "◾", col: 1, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_medium_small_square:", wire: "◽", col: 1, row: 40, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_square_button:", wire: "🔲", col: 24, row: 40, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":white_square_button:", wire: "🔳", col: 24, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":speaker:", wire: "🔈", col: 23, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":sound:", wire: "🔉", col: 23, row: 40, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":loud_sound:", wire: "🔊", col: 23, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mute:", wire: "🔇", col: 23, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mega:", wire: "📣", col: 23, row: 3, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":loudspeaker:", wire: "📢", col: 23, row: 2, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":bell:", wire: "🔔", col: 24, row: 10, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":no_bell:", wire: "🔕", col: 24, row: 11, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":black_joker:", wire: "🃏", col: 5, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":mahjong:", wire: "🀄", col: 5, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":spades:", wire: "♠", col: 2, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clubs:", wire: "♣", col: 2, row: 40, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":hearts:", wire: "♥", col: 2, row: 41, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":diamonds:", wire: "♦", col: 3, row: 1, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flower_playing_cards:", wire: "🎴", col: 10, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":thought_balloon:", wire: "💭", col: 21, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":right_anger_bubble:", wire: "🗯", col: 27, row: 13, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":speech_balloon:", wire: "💬", col: 21, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":left_speech_bubble:", wire: "🗨", col: 27, row: 12, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock1:", wire: "🕐", col: 25, row: 17, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock2:", wire: "🕑", col: 25, row: 18, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock3:", wire: "🕒", col: 25, row: 19, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock4:", wire: "🕓", col: 25, row: 20, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock5:", wire: "🕔", col: 25, row: 21, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock6:", wire: "🕕", col: 25, row: 22, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock7:", wire: "🕖", col: 25, row: 23, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock8:", wire: "🕗", col: 25, row: 24, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock9:", wire: "🕘", col: 25, row: 25, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock10:", wire: "🕙", col: 25, row: 26, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock11:", wire: "🕚", col: 25, row: 27, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock12:", wire: "🕛", col: 25, row: 28, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock130:", wire: "🕜", col: 25, row: 29, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock230:", wire: "🕝", col: 25, row: 30, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock330:", wire: "🕞", col: 25, row: 31, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock430:", wire: "🕟", col: 25, row: 32, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock530:", wire: "🕠", col: 25, row: 33, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock630:", wire: "🕡", col: 25, row: 34, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock730:", wire: "🕢", col: 25, row: 35, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock830:", wire: "🕣", col: 25, row: 36, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock930:", wire: "🕤", col: 25, row: 37, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock1030:", wire: "🕥", col: 25, row: 38, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock1130:", wire: "🕦", col: 25, row: 39, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":clock1230:", wire: "🕧", col: 25, row: 40, category: 7, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ac:", wire: "🇦🇨", col: 33, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ad:", wire: "🇦🇩", col: 33, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ae:", wire: "🇦🇪", col: 33, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-af:", wire: "🇦🇫", col: 34, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ag:", wire: "🇦🇬", col: 34, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ai:", wire: "🇦🇮", col: 34, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-al:", wire: "🇦🇱", col: 34, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-am:", wire: "🇦🇲", col: 34, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ao:", wire: "🇦🇴", col: 34, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-aq:", wire: "🇦🇶", col: 34, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ar:", wire: "🇦🇷", col: 34, row: 8, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-as:", wire: "🇦🇸", col: 34, row: 9, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-at:", wire: "🇦🇹", col: 34, row: 10, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-au:", wire: "🇦🇺", col: 34, row: 11, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-aw:", wire: "🇦🇼", col: 34, row: 12, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ax:", wire: "🇦🇽", col: 34, row: 13, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-az:", wire: "🇦🇿", col: 34, row: 14, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ba:", wire: "🇧🇦", col: 34, row: 15, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bb:", wire: "🇧🇧", col: 34, row: 16, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bd:", wire: "🇧🇩", col: 34, row: 17, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-be:", wire: "🇧🇪", col: 34, row: 18, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bf:", wire: "🇧🇫", col: 34, row: 19, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bg:", wire: "🇧🇬", col: 34, row: 20, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bh:", wire: "🇧🇭", col: 34, row: 21, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bi:", wire: "🇧🇮", col: 34, row: 22, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bj:", wire: "🇧🇯", col: 34, row: 23, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bl:", wire: "🇧🇱", col: 34, row: 24, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bm:", wire: "🇧🇲", col: 34, row: 25, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bn:", wire: "🇧🇳", col: 34, row: 26, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bo:", wire: "🇧🇴", col: 34, row: 27, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bq:", wire: "🇧🇶", col: 34, row: 28, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-br:", wire: "🇧🇷", col: 34, row: 29, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bs:", wire: "🇧🇸", col: 34, row: 30, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bt:", wire: "🇧🇹", col: 34, row: 31, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bv:", wire: "🇧🇻", col: 34, row: 32, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bw:", wire: "🇧🇼", col: 34, row: 33, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-by:", wire: "🇧🇾", col: 34, row: 34, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-bz:", wire: "🇧🇿", col: 34, row: 35, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ca:", wire: "🇨🇦", col: 34, row: 36, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cc:", wire: "🇨🇨", col: 34, row: 37, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cd:", wire: "🇨🇩", col: 34, row: 38, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cf:", wire: "🇨🇫", col: 34, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cg:", wire: "🇨🇬", col: 34, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ch:", wire: "🇨🇭", col: 34, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ci:", wire: "🇨🇮", col: 35, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ck:", wire: "🇨🇰", col: 35, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cl:", wire: "🇨🇱", col: 35, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cm:", wire: "🇨🇲", col: 35, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cn:", wire: "🇨🇳", col: 35, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-co:", wire: "🇨🇴", col: 35, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cp:", wire: "🇨🇵", col: 35, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cr:", wire: "🇨🇷", col: 35, row: 8, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cu:", wire: "🇨🇺", col: 35, row: 9, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cv:", wire: "🇨🇻", col: 35, row: 10, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cw:", wire: "🇨🇼", col: 35, row: 11, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cx:", wire: "🇨🇽", col: 35, row: 12, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cy:", wire: "🇨🇾", col: 35, row: 13, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-cz:", wire: "🇨🇿", col: 35, row: 14, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-de:", wire: "🇩🇪", col: 35, row: 15, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-dg:", wire: "🇩🇬", col: 35, row: 16, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-dj:", wire: "🇩🇯", col: 35, row: 17, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-dk:", wire: "🇩🇰", col: 35, row: 18, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-dm:", wire: "🇩🇲", col: 35, row: 19, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-do:", wire: "🇩🇴", col: 35, row: 20, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-dz:", wire: "🇩🇿", col: 35, row: 21, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ea:", wire: "🇪🇦", col: 35, row: 22, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ec:", wire: "🇪🇨", col: 35, row: 23, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ee:", wire: "🇪🇪", col: 35, row: 24, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-eg:", wire: "🇪🇬", col: 35, row: 25, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-eh:", wire: "🇪🇭", col: 35, row: 26, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-er:", wire: "🇪🇷", col: 35, row: 27, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-es:", wire: "🇪🇸", col: 35, row: 28, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-et:", wire: "🇪🇹", col: 35, row: 29, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-eu:", wire: "🇪🇺", col: 35, row: 30, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-fi:", wire: "🇫🇮", col: 35, row: 31, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-fj:", wire: "🇫🇯", col: 35, row: 32, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-fk:", wire: "🇫🇰", col: 35, row: 33, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-fm:", wire: "🇫🇲", col: 35, row: 34, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-fo:", wire: "🇫🇴", col: 35, row: 35, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-fr:", wire: "🇫🇷", col: 35, row: 36, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ga:", wire: "🇬🇦", col: 35, row: 37, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gb:", wire: "🇬🇧", col: 35, row: 38, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gd:", wire: "🇬🇩", col: 35, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ge:", wire: "🇬🇪", col: 35, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gf:", wire: "🇬🇫", col: 35, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gg:", wire: "🇬🇬", col: 36, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gh:", wire: "🇬🇭", col: 36, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gi:", wire: "🇬🇮", col: 36, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gl:", wire: "🇬🇱", col: 36, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gm:", wire: "🇬🇲", col: 36, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gn:", wire: "🇬🇳", col: 36, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gp:", wire: "🇬🇵", col: 36, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gq:", wire: "🇬🇶", col: 36, row: 8, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gr:", wire: "🇬🇷", col: 36, row: 9, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gs:", wire: "🇬🇸", col: 36, row: 10, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gt:", wire: "🇬🇹", col: 36, row: 11, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gu:", wire: "🇬🇺", col: 36, row: 12, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gw:", wire: "🇬🇼", col: 36, row: 13, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-gy:", wire: "🇬🇾", col: 36, row: 14, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-hk:", wire: "🇭🇰", col: 36, row: 15, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-hm:", wire: "🇭🇲", col: 36, row: 16, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-hn:", wire: "🇭🇳", col: 36, row: 17, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-hr:", wire: "🇭🇷", col: 36, row: 18, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ht:", wire: "🇭🇹", col: 36, row: 19, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-hu:", wire: "🇭🇺", col: 36, row: 20, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ic:", wire: "🇮🇨", col: 36, row: 21, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-id:", wire: "🇮🇩", col: 36, row: 22, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ie:", wire: "🇮🇪", col: 36, row: 23, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-il:", wire: "🇮🇱", col: 36, row: 24, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-im:", wire: "🇮🇲", col: 36, row: 25, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-in:", wire: "🇮🇳", col: 36, row: 26, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-io:", wire: "🇮🇴", col: 36, row: 27, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-iq:", wire: "🇮🇶", col: 36, row: 28, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ir:", wire: "🇮🇷", col: 36, row: 29, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-is:", wire: "🇮🇸", col: 36, row: 30, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-it:", wire: "🇮🇹", col: 36, row: 31, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-je:", wire: "🇯🇪", col: 36, row: 32, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-jm:", wire: "🇯🇲", col: 36, row: 33, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-jo:", wire: "🇯🇴", col: 36, row: 34, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-jp:", wire: "🇯🇵", col: 36, row: 35, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ke:", wire: "🇰🇪", col: 36, row: 36, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kg:", wire: "🇰🇬", col: 36, row: 37, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kh:", wire: "🇰🇭", col: 36, row: 38, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ki:", wire: "🇰🇮", col: 36, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-km:", wire: "🇰🇲", col: 36, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kn:", wire: "🇰🇳", col: 36, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kp:", wire: "🇰🇵", col: 37, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kr:", wire: "🇰🇷", col: 37, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kw:", wire: "🇰🇼", col: 37, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ky:", wire: "🇰🇾", col: 37, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-kz:", wire: "🇰🇿", col: 37, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-la:", wire: "🇱🇦", col: 37, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lb:", wire: "🇱🇧", col: 37, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lc:", wire: "🇱🇨", col: 37, row: 8, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-li:", wire: "🇱🇮", col: 37, row: 9, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lk:", wire: "🇱🇰", col: 37, row: 10, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lr:", wire: "🇱🇷", col: 37, row: 11, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ls:", wire: "🇱🇸", col: 37, row: 12, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lt:", wire: "🇱🇹", col: 37, row: 13, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lu:", wire: "🇱🇺", col: 37, row: 14, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-lv:", wire: "🇱🇻", col: 37, row: 15, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ly:", wire: "🇱🇾", col: 37, row: 16, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ma:", wire: "🇲🇦", col: 37, row: 17, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mc:", wire: "🇲🇨", col: 37, row: 18, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-md:", wire: "🇲🇩", col: 37, row: 19, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-me:", wire: "🇲🇪", col: 37, row: 20, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mf:", wire: "🇲🇫", col: 37, row: 21, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mg:", wire: "🇲🇬", col: 37, row: 22, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mh:", wire: "🇲🇭", col: 37, row: 23, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mk:", wire: "🇲🇰", col: 37, row: 24, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ml:", wire: "🇲🇱", col: 37, row: 25, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mm:", wire: "🇲🇲", col: 37, row: 26, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mn:", wire: "🇲🇳", col: 37, row: 27, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mo:", wire: "🇲🇴", col: 37, row: 28, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mp:", wire: "🇲🇵", col: 37, row: 29, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mq:", wire: "🇲🇶", col: 37, row: 30, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mr:", wire: "🇲🇷", col: 37, row: 31, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ms:", wire: "🇲🇸", col: 37, row: 32, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mt:", wire: "🇲🇹", col: 37, row: 33, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mu:", wire: "🇲🇺", col: 37, row: 34, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mv:", wire: "🇲🇻", col: 37, row: 35, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mw:", wire: "🇲🇼", col: 37, row: 36, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mx:", wire: "🇲🇽", col: 37, row: 37, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-my:", wire: "🇲🇾", col: 37, row: 38, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-mz:", wire: "🇲🇿", col: 37, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-na:", wire: "🇳🇦", col: 37, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-nc:", wire: "🇳🇨", col: 37, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ne:", wire: "🇳🇪", col: 38, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-nf:", wire: "🇳🇫", col: 38, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ng:", wire: "🇳🇬", col: 38, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ni:", wire: "🇳🇮", col: 38, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-nl:", wire: "🇳🇱", col: 38, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-no:", wire: "🇳🇴", col: 38, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-np:", wire: "🇳🇵", col: 38, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-nr:", wire: "🇳🇷", col: 38, row: 8, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-nu:", wire: "🇳🇺", col: 38, row: 9, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-nz:", wire: "🇳🇿", col: 38, row: 10, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-om:", wire: "🇴🇲", col: 38, row: 11, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pa:", wire: "🇵🇦", col: 38, row: 12, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pe:", wire: "🇵🇪", col: 38, row: 13, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pf:", wire: "🇵🇫", col: 38, row: 14, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pg:", wire: "🇵🇬", col: 38, row: 15, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ph:", wire: "🇵🇭", col: 38, row: 16, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pk:", wire: "🇵🇰", col: 38, row: 17, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pl:", wire: "🇵🇱", col: 38, row: 18, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pm:", wire: "🇵🇲", col: 38, row: 19, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pn:", wire: "🇵🇳", col: 38, row: 20, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pr:", wire: "🇵🇷", col: 38, row: 21, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ps:", wire: "🇵🇸", col: 38, row: 22, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pt:", wire: "🇵🇹", col: 38, row: 23, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-pw:", wire: "🇵🇼", col: 38, row: 24, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-py:", wire: "🇵🇾", col: 38, row: 25, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-qa:", wire: "🇶🇦", col: 38, row: 26, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-re:", wire: "🇷🇪", col: 38, row: 27, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ro:", wire: "🇷🇴", col: 38, row: 28, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-rs:", wire: "🇷🇸", col: 38, row: 29, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ru:", wire: "🇷🇺", col: 38, row: 30, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-rw:", wire: "🇷🇼", col: 38, row: 31, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sa:", wire: "🇸🇦", col: 38, row: 32, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sb:", wire: "🇸🇧", col: 38, row: 33, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sc:", wire: "🇸🇨", col: 38, row: 34, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sd:", wire: "🇸🇩", col: 38, row: 35, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-se:", wire: "🇸🇪", col: 38, row: 36, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sg:", wire: "🇸🇬", col: 38, row: 37, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sh:", wire: "🇸🇭", col: 38, row: 38, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-si:", wire: "🇸🇮", col: 38, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sj:", wire: "🇸🇯", col: 38, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sk:", wire: "🇸🇰", col: 38, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sl:", wire: "🇸🇱", col: 39, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sm:", wire: "🇸🇲", col: 39, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sn:", wire: "🇸🇳", col: 39, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-so:", wire: "🇸🇴", col: 39, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sr:", wire: "🇸🇷", col: 39, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ss:", wire: "🇸🇸", col: 39, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-st:", wire: "🇸🇹", col: 39, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sv:", wire: "🇸🇻", col: 39, row: 8, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sx:", wire: "🇸🇽", col: 39, row: 9, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sy:", wire: "🇸🇾", col: 39, row: 10, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-sz:", wire: "🇸🇿", col: 39, row: 11, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ta:", wire: "🇹🇦", col: 39, row: 12, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tc:", wire: "🇹🇨", col: 39, row: 13, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-td:", wire: "🇹🇩", col: 39, row: 14, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tf:", wire: "🇹🇫", col: 39, row: 15, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tg:", wire: "🇹🇬", col: 39, row: 16, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-th:", wire: "🇹🇭", col: 39, row: 17, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tj:", wire: "🇹🇯", col: 39, row: 18, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tk:", wire: "🇹🇰", col: 39, row: 19, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tl:", wire: "🇹🇱", col: 39, row: 20, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tm:", wire: "🇹🇲", col: 39, row: 21, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tn:", wire: "🇹🇳", col: 39, row: 22, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-to:", wire: "🇹🇴", col: 39, row: 23, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tr:", wire: "🇹🇷", col: 39, row: 24, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tt:", wire: "🇹🇹", col: 39, row: 25, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tv:", wire: "🇹🇻", col: 39, row: 26, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tw:", wire: "🇹🇼", col: 39, row: 27, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-tz:", wire: "🇹🇿", col: 39, row: 28, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ua:", wire: "🇺🇦", col: 39, row: 29, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ug:", wire: "🇺🇬", col: 39, row: 30, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-um:", wire: "🇺🇲", col: 39, row: 31, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-us:", wire: "🇺🇸", col: 39, row: 32, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-uy:", wire: "🇺🇾", col: 39, row: 33, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-uz:", wire: "🇺🇿", col: 39, row: 34, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-va:", wire: "🇻🇦", col: 39, row: 35, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-vc:", wire: "🇻🇨", col: 39, row: 36, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ve:", wire: "🇻🇪", col: 39, row: 37, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-vg:", wire: "🇻🇬", col: 39, row: 38, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-vi:", wire: "🇻🇮", col: 39, row: 39, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-vn:", wire: "🇻🇳", col: 39, row: 40, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-vu:", wire: "🇻🇺", col: 39, row: 41, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-wf:", wire: "🇼🇫", col: 40, row: 1, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ws:", wire: "🇼🇸", col: 40, row: 2, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-xk:", wire: "🇽🇰", col: 40, row: 3, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-ye:", wire: "🇾🇪", col: 40, row: 4, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-yt:", wire: "🇾🇹", col: 40, row: 5, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-za:", wire: "🇿🇦", col: 40, row: 6, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-zm:", wire: "🇿🇲", col: 40, row: 7, category: 8, is_zalo_custom: false },
    ZaloEmojiItem { key: ":flag-zw:", wire: "🇿🇼", col: 40, row: 8, category: 8, is_zalo_custom: false },
];

pub const ZALO_EMOJI_KEYWORDS: &[(&str, &str)] = &[
    (":)", "cười, mỉm cười, vui, thân thiện, smile, happy, cười hiền, đỏ mặt, dễ thương, blush, warm, cười tít mắt, smiling eyes, kèo này thơm, hihi, hjhj, ahihi, ahjhj, hihihi, kiki, ngốc, ngốk, dzui, zui, zuôi, ), :)"),
    (":~", "ngượng, ngại ngùng, đỏ mặt, bối rối, shy, blush, awkward, ~, :~"),
    (":b", "ngáp, buồn ngủ, lè lưỡi, yawn, sleepy, tongue, b, :b"),
    (":')", "cười ra nước mắt, xúc động, cảm động, vui mừng, tears of joy, happy tears, cười chảy nước mắt, haha, joy, tears, lol, hài, haiz, nhe răng, smiling with open mouth, nham nhở, cười chết mất, cười cái, cười vui sướng, smiling with smiling eyes, laughing tears, vui sướng, sung sướng, buồn cười, mắc cười, '), :')"),
    ("8-)", "mọt sách, đeo kính, thông minh, ngầu, nerd, glasses, smart, thông thái, hiểu biết, sáng dạ, sáng sủa, intelligent, genius, trí thức, thiên tài, giỏi giang, có học, học thức, dân trí, 8-)"),
    (":-((", "khóc lớn, khóc nức nở, buồn thảm, cry, sob, sad, loud cry, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, đau, pain, ăn hành, đau khổ, anguished, suffering, đau đớn, đớn đau, khóc, -((, :-(("),
    (":$", "xấu hổ, ngại ngùng, đỏ mặt, shy, embarrassed, blush, $, :$"),
    (":3", "mặt mèo, dễ thương, đáng yêu, cute, cat smile, 3, :3"),
    (":z", "ngủ, buồn ngủ, ngủ ngon, khò khò, sleep, sleepy, zzz, z, :z"),
    (":((", "khóc, rất buồn, buồn bã, cry, very sad, tears, khóc lớn, khóc nức nở, buồn thảm, sob, loud cry, sad, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, đau, pain, ăn hành, đau khổ, anguished, suffering, đau đớn, đớn đau, ((, :(("),
    ("&-(", "đau khổ, buồn bã, khóc thút thít, anguish, sad, &-("),
    (":-h", "tức giận, phẫn nộ, giận dữ, bực, angry, mad, furious, -h, :-h"),
    (":p", "lè lưỡi, tinh nghịch, trêu chọc, tongue, playful, trêu, đùa, troll, giỡn, thì sao, rồi sao, điên, crazy, khùng, quởn, mát dây, mad, le lưỡi, lêu lêu, liu liu, p, :p"),
    (":d", "cười lớn, cười tươi, vui vẻ, haha, big smile, grin, happy, hớn hở, vui, smile, cheerful, laugh, cười lăn lộn, rolling on the floor, rotf, khà, khửa, laugh out loud, lol, cười vui sướng, smiling with smiling eyes, joy, laughing tears, vui sướng, sung sướng, buồn cười, cười chảy nước mắt, cười tít mắt, d, :d"),
    (":o", "ngạc nhiên, há hốc, bất ngờ, wow, surprised, open mouth, ồ, gay cấn, hấp dẫn, dramatic, exciting, hồi hộp, căng, mọng, sốc, shock, choáng, bàng hoàng, không thể tin được, ngỡ ngàng, khủng, đậu xanh, hư cấu, o, :o"),
    (":(", "buồn, thất vọng, không vui, sad, frown, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, mất tiền, money with wings, (, :("),
    (";-)", "nháy mắt, tinh nghịch, wink, flirt, gợi ý, đùa, troll, giỡn, trêu, thì sao, rồi sao, vi diệu, winking, cười, laugh, laughing, -), ;-)"),
    ("--b", "buồn, đổ mồ hôi, bó tay, bất lực, sad, sweat, helpless, b, --b"),
    (":))", "cười lăn lộn, cười sặc, haha, big laugh, rofl, hilarious, laugh, )), :))"),
    (":-*", "hôn gió, gửi nụ hôn, yêu, kiss, love, kissing heart, blow a kiss, hun gió, throw a kiss, hôn, hun, chụt, miss u, miss you, xoxoxo, -*, :-*"),
    (";p", "nháy mắt lè lưỡi, nghịch ngợm, winking tongue, playful, p, ;p"),
    (";-d", "cười híp mắt, cười tươi, vui, big smile, laugh, -d, ;-d"),
    ("/-showlove", "thả tim, yêu thương, tỏ tình, show love, heart, showlove, /-showlove"),
    (";d", "cười đắc ý, khoái chí, grin, smirk, d, ;d"),
    (";o", "ngáp, kinh ngạc, há miệng, shock, yawn, o, ;o"),
    (";g", "sợ hãi, kinh hoàng, tái mặt, shocked, pale, scared, g, ;g"),
    ("|-)", "buồn ngủ, ngái ngủ, mệt mỏi, sleepy, tired, |-)"),
    (":!", "giật mình, kinh ngạc, bất ngờ, surprised, startled, !, :!"),
    (":l", "đổ mồ hôi, ngượng, bối rối, sweat, awkward, l, :l"),
    (":>", "haha, cười nhếch mép, vui, cười đểu, grin, smirk, cười híp mắt, sảng khoái, laughing, xd, đùa, troll, giỡn, trêu, thì sao, rồi sao, cười tít mắt, smiling eyes, kèo này thơm, có tâm, happy, dzui, zui, zuôi, dzuôi, >, :>"),
    (":;", "đổ mồ hôi, lo lắng, ngượng, sweat, nervous, :;"),
    (";f", "bực mình, nhăn mặt, giận, annoyed, frown, f, ;f"),
    (":v", "cười ha ha, pacman, trêu, haha, playful, v, :v"),
    (":wipe", "lau mồ hôi, mệt, phù, wipe sweat, relief, wipe, :wipe"),
    (":-dig", "ngoáy mũi, chán, vô tư, dig nose, bored, -dig, :-dig"),
    (":handclap", "vỗ tay, hoan hô, chúc mừng, handclap, clap, applause, bravo, :handclap"),
    ("b-)", "đeo kính râm, ngầu, chất, sunglasses, cool, thông minh, thông thái, hiểu biết, sáng dạ, sáng sủa, smart, intelligent, genius, trí thức, thiên tài, giỏi giang, có học, học thức, dân trí, vi diệu, b-)"),
    (":-r", "ghế phải, phải, right chair, -r, :-r"),
    (":-<", "buồn bã, xị mặt, hờn dỗi, sad, pout, -<, :-<"),
    (":-o", "kinh ngạc, sửng sốt, ngỡ ngàng, surprise, astonished, há hốc, ngạc nhiên, ồ, open mouth, wow, surprised, gay cấn, hấp dẫn, dramatic, exciting, hồi hộp, căng, mọng, sốc, shock, choáng, bàng hoàng, không thể tin được, khủng, đậu xanh, hư cấu, -o, :-o"),
    (";-s", "ngại ngùng, bối rối, bẽn lẽn, embarrassed, awkward, -s, ;-s"),
    (";?", "thắc mắc, nghi hoặc, dấu hỏi, confused, question, ?, ;?"),
    (";-x", "im lặng, bí mật, giữ mồm, silent, quiet, secret, -x, ;-x"),
    (":-f", "ghế trước, ghế, front chair, -f, :-f"),
    ("8*)", "choáng váng, chóng mặt, hoa mắt, dizzy, woozy, 8*)"),
    (";!", "hoảng hốt, giật mình, shock, alarmed, !, ;!"),
    (";-!", "nổi giận, gõ đầu, bực, angry, mad, -!, ;-!"),
    (";xx", "mắt trái tim, mê mẩn, yêu thích, love, heart eyes, crush, xx, ;xx"),
    (":-bye", "tạm biệt, vẫy tay, chào, bye, goodbye, wave, -bye, :-bye"),
    (">-|", "tức giận, lườm, khó chịu, angry face, annoyed, >-|"),
    ("p-(", "tủi thân, buồn bã, mếu, sad face, pout, p-("),
    (":--|", "vô cảm, bình thường, cạn lời, neutral, poker face, --|, :--|"),
    (":q", "khóc thét, kinh hãi, chóng mặt, dizzy, shock, q, :q"),
    ("x-)", "ngầu, tự tin, sành điệu, cool, swagger, x-)"),
    (":*", "hôn, chu mỏ, yêu, kiss, love, hôn gió, gửi nụ hôn, kissing heart, blow a kiss, hun gió, throw a kiss, hun, chụt, miss u, miss you, xoxoxo, *, :*"),
    (";-a", "sợ hãi, hoảng sợ, lo lắng, afraid, scared, -a, ;-a"),
    ("8*", "hoa mắt, choáng, chóng mặt, dizzy, dazed, 8*"),
    (":|", "đơ, cạn lời, không nói nên lời, neutral, speechless, |, :|"),
    (":x", "khóa miệng, bí mật, im lặng, secret, quiet, x, :x"),
    (":t", "buồn nôn, nôn ói, chóng mặt, sick, vomit, t, :t"),
    (";-/", "bối rối, phân vân, khó hiểu, confused, puzzled, -/, ;-/"),
    (":-l", "ghế trái, trái, left chair, -l, :-l"),
    ("$-)", "giàu có, mê tiền, phát tài, rich, money, $-)"),
    ("/-beer", "bia, cụng ly, ăn mừng, zô, beer, cheers, cụng ly bia, chúc mừng, beers, uống, drink, drinking, bung lụa, xõa, bê xê lết, clinking beer mugs, dzo, 100%, trăm phần trăm, cạn ly, cạn li, cụng li, nhậu, lai rai, /-beer"),
    ("/-coffee", "cà phê, trà, giải lao, coffee, cafe, tách trà, hot drink, uống, drink, drinking, hot beverage, /-coffee"),
    ("/-rose", "hoa hồng, tặng hoa, lãng mạn, rose, flower, lãng mạng, romance, romantic, hoa, blossom, bông hồng, /-rose"),
    ("/-fade", "hoa tàn, héo úa, buồn, wilted flower, fade, /-fade"),
    ("/-bd", "bánh sinh nhật, chúc mừng sinh nhật, birthday, cake, birthday cake, happy birthday, hpbd, cmsn, sinh nhật, sinh nhật vui vẻ, sinh nhật dzui dzẻ, sinh nhật zui zẻ, bd, /-bd"),
    ("/-bome", "bom, bùng nổ, tức giận, bomb, boom, đang chờ, tới lâu rồi, chờ nãy giờ, chờ lâu quá, chờ lâu muốn, lâu quá, lâu wá, lâu thế, lâu ơi là lâu, nhanh lên, lẹ lên, sắp tới giờ, sắp hết hạn, sắp hết giờ, gần tới giờ, trễ giờ, bome, /-bome"),
    ("/-cake", "bánh kem, bánh ngọt, sinh nhật, cake, birthday, bánh sinh nhật, chúc mừng sinh nhật, birthday cake, happy birthday, hpbd, cmsn, sinh nhật vui vẻ, sinh nhật dzui dzẻ, sinh nhật zui zẻ, /-cake"),
    ("/-heart", "trái tim, tim đỏ, yêu thích, yêu, heart, love, thích, tim, red heart, /-heart"),
    ("/-break", "tim tan vỡ, thất tình, chia tay, broken heart, tan vỡ, trái tim tan vỡ, heartbreak, break up, không thuộc về nhau, tan nát, vỡ tim, đau lòng, đau trong tim, đau trong lòng, dằm trong tim, trái tim, heart, tim anh, tim em, con tim, break, /-break"),
    ("/-shit", "cục phân, xui xẻo, bựa, shit, poop, ở bẩn, bụi bặm, dơ dáy, đi vệ sinh, mắc ị, mắc ỉa, đại tiện, tiểu tiện, poo, cứt, /-shit"),
    ("/-li", "mặt trời, nắng, buổi sáng, sun, sunny, morning, li, /-li"),
    ("/-flag", "lá cờ, quốc kỳ, cờ, flag, /-flag"),
    ("/-strong", "thích, đồng ý, tuyệt vời, ok, like, thumbs up, approve, số một, hạng nhất, số dzách, giỏi, xứng đáng, hạng 1, vĩ đại, vinh quang, thành tích, huy hoàng, hoàn hảo, chuẩn từng, tuyệt dzời, tuyệt zời, tiệt zời, strong, /-strong"),
    ("/-weak", "không thích, chê, phản đối, dislike, thumbs down, tệ quá, dở tệ, weak, /-weak"),
    ("/-ok", "ok, đồng ý, chuẩn, hoàn hảo, ok hand, perfect, cmnr, không cần chỉnh, ccmnr, cơm mẹ nấu, chất, chính hiệu, đáp án đúng, correct, đúng rồi, đúng đó, hợp lý, hợp lí, chịu, oke, /-ok"),
    ("/-v", "chữ v, chiến thắng, hòa bình, peace, victory, hi, two, v, /-v"),
    ("/-thanks", "cảm ơn, xin lỗi, chắp tay, thanks, pray, cầu nguyện, lạy, please, vi diệu, bí mật, secret, tuyệt mật, nguyện cầu, cầu xin, làm ơn, năn nỉ, plz, cúng, vái, /-thanks"),
    ("/-punch", "nắm đấm, đấm, cố lên, punch, fist, nói dối, dối trá, lừa đảo, lying, scam, láo, xạo, giả tạo, lừa lọc, đấm phát chết luôn, quả đấm, ăn đấm, ăn đòn, quyền anh, /-punch"),
    ("/-share", "bức thư, chia sẻ, gửi tin, share, letter, thư tình, love letter, /-share"),
    ("_()_", "chắp tay, cảm ơn, cầu nguyện, lạy, pray, thanks, xin lỗi, please, vi diệu, bí mật, secret, tuyệt mật, nguyện cầu, cầu xin, làm ơn, năn nỉ, plz, cúng, vái, _()_"),
    ("/-no", "không đồng ý, từ chối, không, no, refuse, person gesturing no, đáp án sai, wrong, sai rồi, cấm, prohibit, restrict, forbid, cấm kị, biển cấm, không được, không đâu, không hề, không có cửa, không dám đâu, never, không bao giờ, /-no"),
    ("/-bad", "tệ, không thích, chê, bad, thumbs down, phản đối, dislike, tệ quá, dở tệ, /-bad"),
    ("/-loveu", "yêu bạn, yêu thương, hạnh phúc, love you, adore, trái tim, ấm áp, smiling hearts, love, loveu, /-loveu"),
    (":grinning:", "grinning, cười, vui, mặt cười, rạng rỡ, smile, happy, nhe răng, smiling with open mouth, nham nhở, cười chết mất, cười cái, cười vui sướng, smiling with smiling eyes, joy, laughing tears, vui sướng, sung sướng, buồn cười, cười chảy nước mắt, mắc cười, amusing, amused, hilarious, hehe, hê hê, hề hề, hehehe, tấu hài, funny, tiếu lâm"),
    (":grimacing:", "grimacing, cười gượng, bối rối, căng thẳng, grimace, awkward, nói dối, dối trá, lừa đảo, lying, scam, láo, xạo, giả tạo, lừa lọc, ghét, hate, không biết, no idea, biết chết liền, éo biết, đếk biết, đéo biết, ếu biết, đếch biết, chẳng biết, chưa biết, giận, rage, tức wa"),
    (":grin:", "grin, cười nhe răng, khoái chí, tươi, beaming, happy, nhe răng, smiling with open mouth, nham nhở, cười chết mất, cười cái, cười vui sướng, smiling with smiling eyes, joy, laughing tears, vui sướng, sung sướng, buồn cười, cười chảy nước mắt, mắc cười, amusing, amused, hilarious, hehe, hê hê, hề hề, hehehe, tấu hài, funny, tiếu lâm"),
    (":joy:", "joy, cười ra nước mắt, cười chảy nước mắt, haha, tears, lol, hài, haiz, nhe răng, smiling with open mouth, nham nhở, cười chết mất, cười cái, cười vui sướng, smiling with smiling eyes, laughing tears, vui sướng, sung sướng, buồn cười, mắc cười, amusing, amused, hilarious, hehe, hê hê, hề hề, hehehe, tấu hài"),
    (":smiley:", "smiley, cười lớn, vui vẻ, hào hứng, happy, joy, hihi, hjhj, ahihi, ahjhj, hihihi, kiki, ngốc, ngốk, cười mỉm, smile, sliming, mỉm chi, thảo mai, cười, laugh, laughing"),
    (":smile:", "smile, cười tươi, hớn hở, vui, cheerful, laugh, cười lăn lộn, rolling on the floor, rotf, khà, khửa, laugh out loud, lol, cười vui sướng, smiling with smiling eyes, joy, laughing tears, vui sướng, sung sướng, buồn cười, cười chảy nước mắt, cười tít mắt, smiling eyes, kèo này thơm, chết vì cười, chết cười, hoho, hohoho, hô hô, haha"),
    (":sweat_smile:", "sweat smile, cười trừ, mồ hôi, ngượng, hú hồn, nervous, relief, thoát nạn, thoát nợ, sống rồi, khoẻ rồi, quê nha, awkward, quế nha, hình như thế, ca này khó, cũng được, cũng đỡ, có còn hơn không, vậy cũng được, zậy cũg dc, sao cũng được, gượng ghịu, ngượng nghịu, bẽn lẽn, cười, laugh, laughing"),
    (":laughing:", "laughing, cười híp mắt, haha, sảng khoái, xd, đùa, troll, giỡn, trêu, thì sao, rồi sao, cười tít mắt, smiling eyes, kèo này thơm, có tâm, vui, happy, dzui, zui, zuôi, dzuôi, hạnh phúc, tốt đẹp, cười, laugh"),
    (":innocent:", "innocent, thiên thần, ngây thơ, ngoan, angel, halo, thông minh, thông thái, hiểu biết, sáng dạ, sáng sủa, smart, intelligent, genius, trí thức, thiên tài, giỏi giang, có học, học thức, dân trí, naive, vô tội, thánh, cười, laugh, laughing"),
    (":wink:", "wink, nháy mắt, tinh nghịch, gợi ý, flirt, đùa, troll, giỡn, trêu, thì sao, rồi sao, vi diệu, winking, cười, laugh, laughing"),
    (":blush:", "blush, cười hiền, đỏ mặt, dễ thương, vui, smile, warm, cười tít mắt, smiling eyes, kèo này thơm, hihi, hjhj, ahihi, ahjhj, hihihi, kiki, ngốc, ngốk, happy, dzui, zui, zuôi, dzuôi, hạnh phúc, tốt đẹp, cười mỉm, sliming, mỉm chi, smiley"),
    (":slightly_smiling_face:", "slightly smiling face, mỉm cười, cười nhẹ, thân thiện, slightly smiling, polite, cười mỉm, smile, sliming, mỉm chi, smiley, thảo mai, cười, laugh, laughing"),
    (":upside_down_face:", "upside down face, cười ngược, trêu chọc, bó tay, upside down, silly, đùa, troll, giỡn, trêu, thì sao, rồi sao, điên, crazy, khùng, quởn, mát dây, mad"),
    (":relaxed:", "relaxed"),
    (":yum:", "yum, ngon miệng, thèm ăn, lè lưỡi, delicious, tasty, ngọt, sweet, thèm nhỏ dãi, drool, ngon thế, yummy"),
    (":relieved:", "relieved, nhẹ nhõm, bình yên, thư giãn, calm, peaceful, thở phào, yên tâm, an tâm, thoát nạn, thoát nợ, sống rồi, khoẻ rồi"),
    (":heart_eyes:", "heart eyes, mắt trái tim, mê mẩn, yêu thích, crush, love, cảm ơn, cám ơn, thank, thanks, thank you, tks, đa tạ, hoàn hảo, chuẩn từng, tuyệt vời, tuyệt dzời, tuyệt zời, tiệt zời, xuất xắc, xinh, đẹp, đáng yêu, cưng, kưng, dễ thương, cute, cuteness, kute, kawaii"),
    (":kissing_heart:", "kissing heart, hôn gió, gửi nụ hôn, yêu, kiss, love, blow a kiss, hun gió, throw a kiss, hôn, hun, chụt, miss u, miss you, xoxoxo"),
    (":kissing:", "kissing, hôn, chu mỏ, dễ thương, kiss, bình tĩnh, calm, huýt sáo, từ từ, gấp gì, không phải lo, lạc quan, thoải mái, vô tư, hôn gió, blow a kiss, hun gió, throw a kiss, hun, chụt, miss u, miss you, xoxoxo"),
    (":kissing_smiling_eyes:", "kissing smiling eyes, hôn gió, blow a kiss, hun gió, throw a kiss, hôn, kiss, hun, chụt, miss u, miss you, xoxoxo"),
    (":kissing_closed_eyes:", "kissing closed eyes, hôn nhắm mắt, ngại ngùng, sweet, hôn gió, blow a kiss, hun gió, throw a kiss, hôn, kiss, hun, chụt, miss u, miss you, xoxoxo"),
    (":stuck_out_tongue_winking_eye:", "stuck out tongue winking eye, nháy mắt lè lưỡi, nhí nhảnh, winking tongue, crazy, đùa, troll, giỡn, trêu, thì sao, rồi sao, lưỡi không xương, dẻo miệng, le lưỡi, tongue, lêu lêu, liu liu, nháy mắt, wink, winking"),
    (":stuck_out_tongue_closed_eyes:", "stuck out tongue closed eyes, nhắm mắt lè lưỡi, nghịch ngợm, squinting tongue, teasing, đùa, troll, giỡn, trêu, thì sao, rồi sao, le lưỡi, tongue, lêu lêu, liu liu, không biết, no idea, biết chết liền, éo biết, đếk biết, đéo biết, ếu biết, đếch biết, chẳng biết, chưa biết"),
    (":stuck_out_tongue:", "stuck out tongue, lè lưỡi, trêu, tinh nghịch, tongue, playful, đùa, troll, giỡn, thì sao, rồi sao, điên, crazy, khùng, quởn, mát dây, mad, le lưỡi, lêu lêu, liu liu, không biết, no idea, biết chết liền, éo biết, đếk biết, đéo biết, ếu biết, đếch biết"),
    (":money_mouth_face:", "money mouth face, mắt tiền, giàu có, phát tài, money mouth, rich, mê tiền, ham giàu, money-mouth, làm giàu không khó, nhà có điều kiện, thực dụng, tiền, money"),
    (":nerd_face:", "nerd face, mọt sách, đeo kính, thông thái, nerd, glasses, smart, thông minh, hiểu biết, sáng dạ, sáng sủa, intelligent, genius, trí thức, thiên tài, giỏi giang, có học, học thức, dân trí, geek, chuyên gia, chuyên viên, chuyên nghiệp, cận thị, loạn thị, đeo kiếng"),
    (":sunglasses:", "sunglasses, ngầu, đeo kính râm, chất, cool, thông minh, thông thái, hiểu biết, sáng dạ, sáng sủa, smart, intelligent, genius, trí thức, thiên tài, giỏi giang, có học, học thức, dân trí, vi diệu, kool, bảnh, kul, cá tính, phong cách, quen với điều đó đi, nổi tiếng"),
    (":hugging_face:", "hugging face, ôm, dang tay ôm, chào đón, hug, hugging, warm, nựng"),
    (":smirk:", "smirk, cười nhếch mép, tự tin, gian manh, smug, đểu, thâm, lầy, đùa, troll, giỡn, trêu, thì sao, rồi sao, nhếch mép, ý kiến gì, ý kiến j, quá dễ, wá dễ, đơn giản, easy, dễ ẹt, nhẹ nhàng, không biết, no idea, biết chết liền, éo biết, đếk biết"),
    (":no_mouth:", "no mouth, không nói nên lời, im lặng, speechless, tắt tiếng, speaker off, silent mode, mute volume, lặng im, silent, câm, dumb, không nói, mặt đơ, neutral, không cảm xúc, đứng hình, bó tay, pó tay, bất lực, expressionless, ứ quan tâm, không quan tâm, cạn lời, không biết nói gì, chắc dzui"),
    (":neutral_face:", "neutral face, vô cảm, bình thường, đơ, neutral, poker face, tào lao, nhảm nhí, xầm xí, vớ vẩn, dzớ dzẩn, zớ zẩn, xàm, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, nghiêm túc, không đùa, thật mà, có thật, ngậm miệng, ngậm cái miệng, câm miệng, câm cái miệng, shut up, shut your mouth"),
    (":expressionless:", "expressionless, chán nản, cạn lời, vô cảm, blank, tào lao, nhảm nhí, xầm xí, vớ vẩn, dzớ dzẩn, zớ zẩn, xàm, nghiêm túc, không đùa, thật mà, có thật, đểu, thâm, lầy, ngậm miệng, ngậm cái miệng, câm miệng, câm cái miệng, shut up, shut your mouth, chán thế, boring, bored, nhàm"),
    (":unamused:", "unamused, lườm, không hài lòng, chán, side eye, tào lao, nhảm nhí, xầm xí, vớ vẩn, dzớ dzẩn, zớ zẩn, xàm, đểu, thâm, lầy, nói dối, dối trá, lừa đảo, lying, scam, láo, xạo, giả tạo, lừa lọc, đùa, troll, giỡn, trêu, thì sao"),
    (":face_with_rolling_eyes:", "face with rolling eyes, đảo mắt, ngán ngẩm, bó tay, eye roll, annoyed, coi thường, disdain, khinh bỉ, khinh khỉnh, làm cao, không thèm, kệ tao, kệ mày, kệ nó, tầm thường, cau mày, frown, không ổn, khó chịu, nản, frowning, frowner"),
    (":thinking_face:", "thinking face, suy nghĩ, thắc mắc, đắn đo, thinking, hmm, ponder, thông minh, thông thái, hiểu biết, sáng dạ, sáng sủa, smart, intelligent, genius, trí thức, thiên tài, giỏi giang, có học, học thức, dân trí, think, trăn trở, vắt óc, tính toán, trầm ngâm, suy tư, pensive, tư lự"),
    (":flushed:", "flushed, đỏ mặt, ngượng ngùng, bất ngờ, embarrassed, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, xấu hổ, xí hổ, ngại, ngượng"),
    (":disappointed:", "disappointed, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp"),
    (":worried:", "worried, lo lắng, bất an, buồn, anxious, phiền quá, annoyed, phiền wá, phiền chết được, annoying, disturbed, disturbing, bực mình, bực bội, bức xúc, ngứa ngáy, gớm, horrible, thất vọng, disappointed, hụt hẫng, thôi xong, biết thế, có phải tốt hơn, giá như, giá mà, băn khoăn, bối rối, lo"),
    (":angry:", "angry, tức giận, cau có, bực, mad, tào lao, nhảm nhí, xầm xí, vớ vẩn, dzớ dzẩn, zớ zẩn, xàm, nghiêm túc, không đùa, thật mà, có thật, nói dối, dối trá, lừa đảo, lying, scam, láo, xạo, giả tạo, lừa lọc, ghét, hate, không biết, no idea"),
    (":rage:", "rage, giận dữ, phẫn nộ, đỏ mặt, pouting, furious, tào lao, nhảm nhí, xầm xí, vớ vẩn, dzớ dzẩn, zớ zẩn, xàm, nghiêm túc, không đùa, thật mà, có thật, ghét, hate, sốc, shock, choáng, bàng hoàng, không thể tin được, ngỡ ngàng, khủng, đậu xanh, hư cấu, mất nết, bực"),
    (":pensive:", "pensive, buồn bã, trầm tư, thất vọng, sad, down, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp, suy nghĩ, think, trăn trở, vắt óc, tính toán, trầm ngâm, suy tư"),
    (":confused:", "confused, bối rối, phân vân, khó xử, unsure, tào lao, nhảm nhí, xầm xí, vớ vẩn, dzớ dzẩn, zớ zẩn, xàm, cực khó, khó vl, khó cực kì, chịu thôi, chịu thua, khó ơi là khó, bế tắc, điên, crazy, khùng, quởn, mát dây, mad, không biết, no idea, biết chết liền, éo biết"),
    (":slightly_frowning_face:", "slightly frowning face, hơi buồn, xị mặt, slightly frowning, sad, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, xui, unlucky, đen đủi, nhọ, số khổ, khổ quá, khổ wá, bất công, nát bét, thất bại, thua rồi, nhục, đen vậy, đen quá, đen wá, rõ khổ, sung sướng gì"),
    (":white_frowning_face:", "white frowning face, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, xui, unlucky, đen đủi, nhọ, số khổ, khổ quá, khổ wá, bất công, nát bét, thất bại, thua rồi, nhục, đen vậy, đen quá, đen wá, rõ khổ, sung sướng gì"),
    (":persevere:", "persevere, đểu, thâm, lầy, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, điên, crazy, khùng, quởn, mát dây, mad, phiền quá, annoyed, phiền wá, phiền chết được, annoying, disturbed, disturbing, bực mình, bực bội"),
    (":confounded:", "confounded, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp, cau mày"),
    (":tired_face:", "tired face, mồ hôi, chảy mỡ, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, điên, crazy, khùng, quởn, mát dây, mad, mặt trời, sun, nắng, rực rỡ, nóng, nực, phiền quá, annoyed, phiền wá, phiền chết được"),
    (":weary:", "weary, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, xui, unlucky, đen đủi, nhọ, số khổ, khổ quá, khổ wá, bất công, nát bét, thất bại, thua rồi"),
    (":triumph:", "triumph, hậm hực, bực bội, phì khói, huff, frustrated, nhẹ nhõm, thở phào, yên tâm, an tâm, tự tin, confident, fearlless, chơi luôn, sợ j, sợ gì, chấp, tới luôn, chơi lun, chuẩn men, hoàn thành, released, prouded, tự hào, vinh dự, bá đạo, oách, oai, chiến thắng"),
    (":open_mouth:", "open mouth, há hốc, ngạc nhiên, ồ, wow, surprised, gay cấn, hấp dẫn, dramatic, exciting, hồi hộp, căng, mọng, sốc, shock, choáng, bàng hoàng, không thể tin được, ngỡ ngàng, khủng, đậu xanh, hư cấu, mất nết, woa, really, vậy cơ à, thật ư, thế cơ à, whoa"),
    (":scream:", "scream, sốc, shock, choáng, bàng hoàng, không thể tin được, ngỡ ngàng, khủng, đậu xanh, hư cấu, mất nết, sợ, scared, fear, rợn, hết hồn, hú hồn, hết cả hồn, terrified, lo sợ, sợ hãi, kinh hãi, kinh dị, run, trời ơi"),
    (":fearful:", "fearful, đểu, thâm, lầy, điên, crazy, khùng, quởn, mát dây, mad, sốc, shock, choáng, bàng hoàng, không thể tin được, ngỡ ngàng, khủng, đậu xanh, hư cấu, mất nết, sợ, scared, fear, rợn, hết hồn"),
    (":cold_sweat:", "cold sweat, mồ hôi, chảy mỡ, cực khó, khó vl, khó cực kì, chịu thôi, chịu thua, khó ơi là khó, bế tắc, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, nhẹ nhõm, thở phào, yên tâm, an tâm, mặt trời, sun, nắng, rực rỡ, nóng"),
    (":hushed:", "hushed, ngỡ ngàng, sửng sốt, stunned, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, gay cấn, hấp dẫn, dramatic, exciting, hồi hộp, căng, mọng, woa, really, vậy cơ à, thật ư, thế cơ à, whoa, wow"),
    (":frowning:", "frowning, đểu, thâm, lầy, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp, cau mày, frown, không ổn, khó chịu, nản, frowner, phiền quá, annoyed, phiền wá, phiền chết được"),
    (":anguished:", "anguished, mồ hôi, chảy mỡ, đểu, thâm, lầy, cực khó, khó vl, khó cực kì, chịu thôi, chịu thua, khó ơi là khó, bế tắc, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, đau, pain, ăn hành, mặt trời, sun, nắng"),
    (":cry:", "cry, khóc, rơi lệ, buồn, tear, sad, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp, xui, unlucky, đen đủi, nhọ, số khổ, khổ quá, khổ wá, bất công, nát bét, thất bại, thua rồi, nhục, đen vậy, đen quá"),
    (":disappointed_relieved:", "disappointed relieved, cực khó, khó vl, khó cực kì, chịu thôi, chịu thua, khó ơi là khó, bế tắc, khó khăn, căng thẳng, căng lắm, căng như dây đàn, khó lắm, không dễ, đau, pain, ăn hành, dở, terible, khó nuốt, không nuốt nổi, nuốt không trôi, như hạch, thấy ghê, mắc ói"),
    (":sleepy:", "sleepy, buồn ngủ, ngái ngủ, mệt, tired"),
    (":sweat:", "sweat, tội nghiệp, đáng thương, tiếc cho, thương cho, khổ thân, ế, chịu khó, mồ hôi, chảy mỡ, chán thế, boring, bored, nhàm, chán, mặt đơ, neutral, không cảm xúc, đứng hình, bó tay, pó tay, bất lực, expressionless, ứ quan tâm, không quan tâm"),
    (":sob:", "sob, khóc lớn, khóc nức nở, buồn thảm, loud cry, sad, nhớ nhung, nhớ quá, nhớ wá, nhớ ghê gớm, nhớ chết đi, nhớ ơi là nhớ, đang nhớ, đau, pain, ăn hành, đau khổ, anguished, suffering, đau đớn, đớn đau, khóc, cry, crying, tổn thương, ứ chịu, đừng mà, huhu, hiu hiu, hic"),
    (":dizzy_face:", "dizzy face, choáng váng, ngất xỉu, hoa mắt, dizzy, knocked out, điên, crazy, khùng, quởn, mát dây, mad, mẹ ơi, má ơi, cha mẹ ơi, cha mạ ơi, thần linh ơi, ba má ơi, thầy u ơi, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp, xui"),
    (":astonished:", "astonished, kinh ngạc, bất ngờ, sốc, shocked, shock, choáng, bàng hoàng, không thể tin được, ngỡ ngàng, khủng, đậu xanh, hư cấu, mất nết, woa, really, vậy cơ à, thật ư, thế cơ à, whoa, wow, trời ơi, oh my god, oh my gosh, omg, oh my godness, ngạc nhiên"),
    (":zipper_mouth_face:", "zipper mouth face, khóa miệng, giữ bí mật, im lặng, zipper mouth, secret, ngậm miệng, ngậm cái miệng, câm miệng, câm cái miệng, shut up, shut your mouth, bí mật, tuyệt mật, lặng im, silent"),
    (":mask:", "mask, đeo khẩu trang, ốm, bệnh, sick, health, mồ hôi, chảy mỡ, bịnh, cảm, cúm, ô nhiễm"),
    (":face_with_thermometer:", "face with thermometer, sốt, cặp nhiệt độ, ốm, thermometer, fever, sick, sốt cao, bệnh, bịnh, cảm, cúm, ô nhiễm"),
    (":face_with_head_bandage:", "face with head bandage, băng đầu, bị thương, đau, head bandage, hurt, thương tích, băng bó, pain, ăn hành"),
    (":sleeping:", "sleeping, ngủ, ngủ ngon, khò khò, zzz, sleep, chán thế, boring, bored, nhàm, chán, buồn ngủ, sleepy, khò, ngủ sớm, ngủ muộn, đi ngủ"),
    (":zzz:", "zzz, buồn ngủ, sleep, sleeping, sleepy, ngủ, khò, ngủ sớm, ngủ muộn, đi ngủ"),
    (":hankey:", "hankey, ở bẩn, bụi bặm, dơ dáy, đi vệ sinh, mắc ị, mắc ỉa, đại tiện, tiểu tiện, cục phân, poo, cứt, shit"),
    (":smiling_imp:", "smiling imp, tiểu quỷ, tinh ranh, cười gian, devil"),
    (":imp:", "imp, quỷ nhỏ, quỷ con, khè, con quỷ, orge, quỷ sứ"),
    (":japanese_ogre:", "japanese ogre, con quỷ, orge, quỷ sứ"),
    (":japanese_goblin:", "japanese goblin, con quỷ, orge, quỷ sứ"),
    (":skull:", "skull, đầu lâu, chết cười, cạn lời, dead, có độc, chết người, chết"),
    (":ghost:", "ghost, con ma, hù, halloween, boo, chết, dead, ma cỏ, hù dọa, khè khè"),
    (":alien:", "alien, ngoài hành tinh"),
    (":robot_face:", "robot face, người máy, robot, tự động, bot"),
    (":smiley_cat:", "smiley cat, hoho, hohoho, hô hô, hihi, hjhj, ahihi, ahjhj, hihihi, kiki, ngốc, ngốk, haha, hahaha, kk, kkk, kakaka"),
    (":smile_cat:", "smile cat, mắc cười, amusing, amused, hilarious, hehe, hê hê, hề hề, hehehe, tấu hài, funny, tiếu lâm, kekeke, keke"),
    (":joy_cat:", "joy cat, hài, haiz, chết vì cười, chết cười"),
    (":heart_eyes_cat:", "heart eyes cat, đáng yêu, cưng, kưng, dễ thương, cute, cuteness, kute, kawaii, thích ghê, thích quá, thích wá, hâm mộ, ngưỡng mộ, yêu luôn, iêu luôn, iu lun, yêu rồi, iêu rồi, iu rồi, si, thích, thumbs up, like, thú vị"),
    (":smirk_cat:", "smirk cat, phiền quá, annoyed, phiền wá, phiền chết được, annoying, disturbed, disturbing, bực mình, bực bội, bức xúc, ngứa ngáy"),
    (":kissing_cat:", "kissing cat, bình tĩnh, calm, huýt sáo, từ từ, gấp gì, không phải lo, lạc quan, thoải mái, vô tư, hôn gió, blow a kiss, hun gió, throw a kiss, hôn, kiss, hun, chụt, miss u, miss you, xoxoxo"),
    (":scream_cat:", "scream cat, mất tiền, money with wings, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp, cau mày, frown, không ổn, khó chịu, nản, frowning, frowner, xui, unlucky, đen đủi, nhọ, số khổ, khổ quá, khổ wá"),
    (":crying_cat_face:", "crying cat face, mít ướt, sob, sobbing, nhỏng nhẻo, snivel, khóc, cry, crying, tổn thương, ứ chịu, đừng mà, huhu, hiu hiu, hic, hix, chảy nước mắt, ahuhu, hx, phũ"),
    (":pouting_cat:", "pouting cat, còn khuya, còn lâu, mơ đi, giận, rage, tức wa, đừng giỡn, đừng đùa, dám chơi, đừng nhờn, không chơi nữa, bỏ nha, cái quái gì thế, cái quần gì thế, tức, angry, hận, hựn, gay gắt, cái vẹo gì thế"),
    (":raised_hands:", "raised hands, tung hô, tuyệt vời, ăn mừng, raising hands, hooray, yomost, hura, sảng khoái, yeah, hai tay, giơ tay, raised hand, ý kiến, phát biểu, vâng, hoàn thành, released, triumph, prouded, tự hào, vinh dự, bá đạo, oách, oai, chiến thắng, victory, thắng rồi, gánh team"),
    (":clap:", "clap, vỗ tay, hoan hô, chúc mừng, applause, bravo, hoàn hảo, chuẩn từng, tuyệt vời, tuyệt dzời, tuyệt zời, tiệt zời, xuất xắc, xinh, đẹp, vi diệu, chuẩn, cmnr, không cần chỉnh, ccmnr, cơm mẹ nấu, chất, chính hiệu, clapping hands, pháo tay, hoàn thành, released, triumph, prouded"),
    (":wave:", "wave, vẫy tay, xin chào, tạm biệt, hello, bye, chào, bàn tay, open hands, waving hand"),
    (":+1:", "+1, thích, đồng ý, tuyệt vời, ok, thumbs up, like, approve, số một, hạng nhất, số dzách, giỏi, xứng đáng, hạng 1, vĩ đại, vinh quang, thành tích, huy hoàng, hoàn hảo, chuẩn từng, tuyệt dzời, tuyệt zời, tiệt zời, xuất xắc, xinh, đẹp, chuẩn, cmnr, không cần chỉnh, ccmnr, cơm mẹ nấu"),
    (":-1:", "1, không thích, chê, phản đối, thumbs down, dislike, tệ quá, dở tệ"),
    (":facepunch:", "facepunch, nói dối, dối trá, lừa đảo, lying, scam, láo, xạo, giả tạo, lừa lọc, nắm đấm, fist, đấm phát chết luôn, quả đấm, ăn đấm, ăn đòn, quyền anh, đấm bốc"),
    (":fist:", "fist, nói dối, dối trá, lừa đảo, lying, scam, láo, xạo, giả tạo, lừa lọc, nắm đấm, đấm phát chết luôn, quả đấm, ăn đấm, ăn đòn, quyền anh, đấm bốc"),
    (":v:", "v, chữ v, hòa bình, chiến thắng, hi, victory, peace, two, selfie, selfi, tự sướng, sống ảo, thắng rồi, gánh team, cân team"),
    (":ok_hand:", "ok hand, ok, đồng ý, chuẩn, hoàn hảo, perfect, cmnr, không cần chỉnh, ccmnr, cơm mẹ nấu, chất, chính hiệu, đáp án đúng, correct, đúng rồi, đúng đó, hợp lý, hợp lí, chịu, oke, okie, ô kê, sẵn sàng"),
    (":hand:", "hand, dừng lại, giơ tay, đập tay, raised hand, stop, high five, ý kiến, phát biểu, vâng"),
    (":open_hands:", "open hands, mở rộng vòng tay, đón nhận, bàn tay, hai tay, raised hands"),
    (":muscle:", "muscle, cơ bắp, mạnh mẽ, cố lên, strong, flex, bicep, tập thể hình, tập tạ, tập gym, khỏe"),
    (":pray:", "pray, cảm ơn, xin lỗi, cầu nguyện, lạy, thanks, please, vi diệu, bí mật, secret, tuyệt mật, nguyện cầu, cầu xin, làm ơn, năn nỉ, plz, cúng, vái"),
    (":point_up:", "point up, giơ một ngón, chú ý, số 1, index pointing up, one, số một, hạng nhất, số dzách, giỏi, xứng đáng, hạng 1, vĩ đại, vinh quang, thành tích, huy hoàng, ngón tay, finger"),
    (":point_up_2:", "point up 2, chỉ lên, ở trên, point up, số một, hạng nhất, số dzách, giỏi, xứng đáng, hạng 1, vĩ đại, vinh quang, thành tích, huy hoàng, hướng bắc, north, đi thẳng, phương bắc, ngón tay, finger, lên, up pointing, trên"),
    (":point_down:", "point down, chỉ xuống, ở dưới, ngón tay, finger, xuống, down pointing, dưới, đằng sau"),
    (":point_left:", "point left, chỉ trái, bên trái, ngón tay, finger, left pointing, rẽ trái, tay trái"),
    (":point_right:", "point right, chỉ phải, bên phải, rẽ phải, quẹo phải, tay phải, ngón tay, finger"),
    (":middle_finger:", "middle finger, ngón tay thối, ngón tay, finger"),
    (":raised_hand_with_fingers_splayed:", "raised hand with fingers splayed, xòe bàn tay, năm ngón, hi, hand splayed, five, bàn tay, open hands, giơ tay, raised hand, ý kiến, phát biểu, vâng"),
    (":the_horns:", "the horns, rock, hết mình, ngầu, rock on, horns, you rock, hay lắm, nhạc rock, heavy metal"),
    (":spock-hand:", "spock hand, chào vulcan, tay, vulcan salute, chào, hello"),
    (":writing_hand:", "writing hand, viết, ký tên, ghi chú, sign, viết văn, sáng tác, nhà văn, nhà thơ, văn thơ, chép phạt"),
    (":nail_care:", "nail care, sơn móng tay, làm đẹp, sang chảnh, nail polish, fabulous, làm móng, làm nail"),
    (":lips:", "lips, nhiều chuyện, talkative, buôn dưa lê, tám chuyện, bà tám, miệng, mouth"),
    (":tongue:", "tongue, le lưỡi"),
    (":ear:", "ear, tai"),
    (":nose:", "nose, mũi"),
    (":eye:", "eye, mắt, quan sát, theo dõi, watch, con mắt"),
    (":eyes:", "eyes, đôi mắt, hóng, nhìn xem, look, watching, con mắt, eye"),
    (":bust_in_silhouette:", "bust in silhouette, vô danh, ai đó, người nào đó, danh bạ, someone, anonymous, đứa nào đó, thằng nào đó, con nào đó, khách, user, customer"),
    (":busts_in_silhouette:", "busts in silhouette, khách, user, customer"),
    (":speaking_head_in_silhouette:", "speaking head in silhouette, nhiều chuyện, talkative, buôn dưa lê, tám chuyện, bà tám, trò chuyện, speech balloon, nói chuyện, chat, chatting, nói lên, diễn thuyết, diễn giả, hội thảo"),
    (":baby:", "baby, em bé, trẻ em, trẻ sơ sinh, con nít, trẻ con"),
    (":boy:", "boy, trẻ trung, young, tươi trẻ, tươi tắn, con trai, thằng"),
    (":girl:", "girl, trẻ trung, young, tươi trẻ, tươi tắn, con gái, nữ, con ranh, con kia"),
    (":man:", "man, đàn ông, men"),
    (":woman:", "woman, đàn bà, phụ nữ, women"),
    (":person_with_blond_hair:", "person with blond hair, trẻ trung, young, tươi trẻ, tươi tắn, tóc vàng, hot girl"),
    (":older_man:", "older man, héo, tàn, già rồi, già cỗi, lớn tuổi, tuổi xế chiều, cây cao bóng cả, già lão, lão, ông lão, ông nội, ông ngoại"),
    (":older_woman:", "older woman, héo, tàn, già rồi, già cỗi, lớn tuổi, tuổi xế chiều, cây cao bóng cả, già lão, lão, bà lão, bà nội, bà ngoại"),
    (":man_with_gua_pi_mao:", "man with gua pi mao, người tàu, chinese, người hoa"),
    (":man_with_turban:", "man with turban, hồi giáo, muslin, đạo hồi"),
    (":cop:", "cop, cảnh sát, công an, pikachu, đi tù, bị bắt, bị tóm"),
    (":construction_worker:", "construction worker, công nhân, worker, thợ"),
    (":guardsman:", "guardsman, bảo vệ, guard, lính gác"),
    (":sleuth_or_spy:", "sleuth or spy, thám tử, điệp viên, spy, detective, conan"),
    (":santa:", "santa, héo, tàn, già rồi, già cỗi, lớn tuổi, tuổi xế chiều, cây cao bóng cả, già lão, lão, noel, giáng sinh, noen, christmas, xmas, ông già noel, santa claus, ông già tuyết"),
    (":angel:", "angel, trẻ trung, young, tươi trẻ, tươi tắn, đáng yêu, cưng, kưng, dễ thương, cute, cuteness, kute, kawaii, thích ghê, thích quá, thích wá, hâm mộ, ngưỡng mộ, yêu luôn, iêu luôn, iu lun, yêu rồi, iêu rồi, iu rồi, si"),
    (":princess:", "princess, trẻ trung, young, tươi trẻ, tươi tắn, công chúa"),
    (":bride_with_veil:", "bride with veil, cô dâu, bride"),
    (":walking:", "walking, người đi bộ, pedestrian, khách bộ hành, bắt pokemon, lang thang"),
    (":runner:", "runner, chạy, trốn, chuồn thôi, chuồn lẹ, chuồn mau, tẩu vi thượng sách, tẩu là thượng sách, thể thao, sport, điền kinh, marathon, ma ra tông, running"),
    (":dancer:", "dancer, bung lụa, xõa, bê xê lết, nhảy, múa, quẩy, khiêu vũ, dancing, vũ công, vũ trường, chúc mừng, confetti ball, ăn mừng, tưng bừng, hoành tráng"),
    (":dancers:", "dancers, đáng yêu, cưng, kưng, dễ thương, cute, cuteness, kute, kawaii, thích ghê, thích quá, thích wá, hâm mộ, ngưỡng mộ, yêu luôn, iêu luôn, iu lun, yêu rồi, iêu rồi, iu rồi, si, vũ nữ, playgirl, cosplay, người mẫu"),
    (":couple:", "couple, chơi với gái, chơi với trai, chơi với gấu, cặp đôi, cặp bồ, bồ bịch"),
    (":two_men_holding_hands:", "two men holding hands, anh em, đam mỹ, bằng hữu, gay, đồng chí, huynh đệ, đồng bọn, chơi với trai"),
    (":two_women_holding_hands:", "two women holding hands, chị em, bách hợp, lesbian, tỉ muôi, chơi với gái"),
    (":bow:", "bow, cầu nguyện, pray, nguyện cầu, cầu xin, làm ơn, năn nỉ, please, plz, lạy, cúng, vái"),
    (":information_desk_person:", "information desk person, thông tin, information, tiếp tân, receptionist, reception, thư kí, assistant, secretary"),
    (":no_good:", "no good, không đồng ý, từ chối, không, person gesturing no, đáp án sai, wrong, sai rồi, cấm, prohibit, restrict, forbid, cấm kị, biển cấm, không được, không đâu, không hề, không có cửa, không dám đâu, never, không bao giờ, không bao vờ, ne vờ"),
    (":ok_woman:", "ok woman, đồng ý, ok, vòng tay, person gesturing ok, đáp án đúng, correct, đúng rồi, đúng đó, hợp lý, hợp lí, chịu, oke, okie, ô kê, sẵn sàng, hai tay, raised hands, chiến thắng, victory, thắng rồi, gánh team, cân team"),
    (":raising_hand:", "raising hand, giơ tay phát biểu, xin hỏi, question, đồng ý, accept, chấp nhận, giơ tay, raised hand, ý kiến, phát biểu, vâng"),
    (":person_with_pouting_face:", "person with pouting face, còn khuya, còn lâu, mơ đi"),
    (":person_frowning:", "person frowning, chán thế, boring, bored, nhàm, chán"),
    (":haircut:", "haircut, cắt tóc"),
    (":massage:", "massage, mát xa"),
    (":couple_with_heart:", "couple with heart, đám cưới, wedding, lễ cưới, duyên phận, heart arrow, chơi với gấu, cặp đôi, cặp bồ, bồ bịch, yêu, love, iu, iêu, tình yêu, tình iu, tình iêu, tình cảm, tình củm, ngôn tình"),
    (":woman-heart-woman:", "woman heart woman, chị em, bách hợp, lesbian, tỉ muôi, yêu, love, iu, iêu, tình yêu, tình iu, tình iêu, tình cảm, tình củm, ngôn tình"),
    (":man-heart-man:", "man heart man, anh em, đam mỹ, bằng hữu, gay, đồng chí, huynh đệ, đồng bọn, yêu, love, iu, iêu, tình yêu, tình iu, tình iêu, tình cảm, tình củm, ngôn tình"),
    (":couplekiss:", "couplekiss, lãng mạng, romance, romantic, lãng mạn, đám cưới, wedding, lễ cưới, hôn, kiss, hun, chụt, miss u, miss you, xoxoxo, yêu, love, iu, iêu, tình yêu, tình iu, tình iêu, tình cảm, tình củm, ngôn tình"),
    (":woman-kiss-woman:", "woman kiss woman, chị em, bách hợp, lesbian, tỉ muôi, hôn, kiss, hun, chụt, miss u, miss you, xoxoxo"),
    (":man-kiss-man:", "man kiss man, anh em, đam mỹ, bằng hữu, gay, đồng chí, huynh đệ, đồng bọn, hôn, kiss, hun, chụt, miss u, miss you, xoxoxo"),
    (":family:", "family, gia đình"),
    (":man-woman-girl:", "man woman girl, gia đình, family"),
    (":man-woman-girl-boy:", "man woman girl boy, gia đình, family"),
    (":man-woman-boy-boy:", "man woman boy boy, gia đình, family"),
    (":man-woman-girl-girl:", "man woman girl girl, gia đình, family"),
    (":woman-woman-boy:", "woman woman boy, gia đình, family"),
    (":woman-woman-girl:", "woman woman girl, gia đình, family"),
    (":woman-woman-girl-boy:", "woman woman girl boy, gia đình, family"),
    (":woman-woman-boy-boy:", "woman woman boy boy, gia đình, family"),
    (":woman-woman-girl-girl:", "woman woman girl girl, gia đình, family"),
    (":man-man-boy:", "man man boy, gia đình, family"),
    (":man-man-girl:", "man man girl, gia đình, family"),
    (":man-man-girl-boy:", "man man girl boy, gia đình, family"),
    (":man-man-boy-boy:", "man man boy boy, gia đình, family"),
    (":man-man-girl-girl:", "man man girl girl, gia đình, family"),
    (":womans_clothes:", "womans clothes, thời trang, fashion, mốt, mode, quần áo, clothes"),
    (":shirt:", "shirt, thời trang, fashion, mốt, mode, quần áo, clothes, áo thun, t-shirt"),
    (":jeans:", "jeans, thời trang, fashion, mốt, mode, quần áo, clothes, quần"),
    (":necktie:", "necktie, cà vạt"),
    (":dress:", "dress, thời trang, fashion, mốt, mode, quần áo, clothes, váy, đầm"),
    (":bikini:", "bikini, tắm biển, đi biển, ra biển, dạo biển, thời trang, fashion, mốt, mode, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng, hè đến, hạ đến, làm sao phải mặc, lộ hàng"),
    (":kimono:", "kimono, quần áo, clothes"),
    (":lipstick:", "lipstick, son"),
    (":kiss:", "kiss, vết son, kiss mark, dấu môi, vệt son"),
    (":footprints:", "footprints, dấu chân"),
    (":high_heel:", "high heel, thời trang, fashion, mốt, mode, giày cao gót, high-heeled shoe"),
    (":sandal:", "sandal, woman sandal"),
    (":boot:", "boot, giày cao gót, high-heeled shoe"),
    (":mans_shoe:", "mans shoe, giày, giầy, giày tây, shoe, giầy tây"),
    (":athletic_shoe:", "athletic shoe, giày, giầy, giày thể thao"),
    (":womans_hat:", "womans hat, thời trang, fashion, mốt, mode, nón nữ, woman hat, che nắng, đi nắng, mũ nữ, mũ rộng vành, nón rộng vành"),
    (":tophat:", "tophat, nón chóp cao, top hat, mũ chóp cao"),
    (":helmet_with_white_cross:", "helmet with white cross, mũ bảo hiểm, mũ bảo hộ, nón bảo hiểm, nón bảo hộ, helmet"),
    (":mortar_board:", "mortar board, mũ tốt nghiệp, đại học, học tập, graduation cap, school, nón tốt nghiệp"),
    (":crown:", "crown, vương niệm, mũ niệm"),
    (":school_satchel:", "school satchel, cặp học sinh, cặp táp"),
    (":pouch:", "pouch, túi"),
    (":purse:", "purse, ví"),
    (":handbag:", "handbag, túi sách"),
    (":briefcase:", "briefcase, cặp công sở, công việc, đi làm, work, business, cặp xách, vali, valy, va ly"),
    (":eyeglasses:", "eyeglasses, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, thời trang, fashion, mốt, mode, kính, kiếng"),
    (":dark_sunglasses:", "dark sunglasses, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, kính, eyeglasses, kiếng"),
    (":ring:", "ring, đám cưới, wedding, lễ cưới, nhẫn"),
    (":closed_umbrella:", "closed umbrella, cây dù, ô dù, tạnh mưa, hết mưa"),
    (":dog:", "dog, con chó, cún cưng, puppy, ngu ngốc, stupid, bựa, đần, dốt, mất dạy, thất học, ngu, vô học, chó, dog face, mặt chó, cún con, cờ hó"),
    (":cat:", "cat, con mèo, mèo con, kitty, thức đêm, ăn đêm, thức khuya, mèo, mặt mèo, miêu"),
    (":mouse:", "mouse, con chuột, chuột, rat"),
    (":hamster:", "hamster, chuột hamster"),
    (":rabbit:", "rabbit, con thỏ, bunny, thỏ"),
    (":bear:", "bear, con gấu, gấu"),
    (":panda_face:", "panda face, gấu trúc, panda, thức đêm, ăn đêm, thức khuya"),
    (":koala:", "koala, gấu túi koala, gấu túi"),
    (":tiger:", "tiger, con hổ, cọp, hình xăm, tha thu, tattoo, đi xăm, hổ"),
    (":lion_face:", "lion face, sư tử, lion, leo"),
    (":cow:", "cow, con bò, ngu ngốc, stupid, bựa, đần, dốt, mất dạy, thất học, ngu, vô học, bò"),
    (":pig:", "pig, con heo, lợn, ngu ngốc, stupid, bựa, đần, dốt, mất dạy, thất học, ngu, vô học, heo, trư bát giới"),
    (":pig_nose:", "pig nose, mũi heo, mũi lợn"),
    (":frog:", "frog, con ếch, ếch, frog face"),
    (":octopus:", "octopus, hải sản, seafood, bạch tuộc"),
    (":monkey_face:", "monkey face, con khỉ, monkey, khỉ"),
    (":see_no_evil:", "see no evil, không thấy, blind, mù, bịt mắt, che mắt"),
    (":hear_no_evil:", "hear no evil, không nghe, deaf, điếc"),
    (":speak_no_evil:", "speak no evil, ngậm miệng, ngậm cái miệng, câm miệng, câm cái miệng, shut up, shut your mouth, bí mật, secret, tuyệt mật, lặng im, silent, im lặng, câm, dumb, không nói"),
    (":monkey:", "monkey, khỉ"),
    (":chicken:", "chicken, con gà, gà"),
    (":penguin:", "penguin, chim cánh cụt"),
    (":bird:", "bird, con chim, chim"),
    (":baby_chick:", "baby chick, gà con"),
    (":hatching_chick:", "hatching chick, gà con, baby chick, gà mới nở, trứng nở"),
    (":hatched_chick:", "hatched chick, chim, bird"),
    (":wolf:", "wolf, sói"),
    (":boar:", "boar, heo rừng, lợn rừng"),
    (":horse:", "horse, ngựa"),
    (":unicorn_face:", "unicorn face, ngựa một sừng, Unicorn, kỳ lân"),
    (":bee:", "bee, con ong, chăm chỉ, honeybee, ong mật, honey bee"),
    (":bug:", "bug, ở bẩn, bụi bặm, dơ dáy, côn trùng, rết, con sâu"),
    (":snail:", "snail, ốc sên"),
    (":beetle:", "beetle, bọ cánh cứng, lady beetle, bọ rùa, cánh cam"),
    (":ant:", "ant, ở bẩn, bụi bặm, dơ dáy, kiến"),
    (":spider:", "spider, nhện"),
    (":scorpion:", "scorpion, bọ cạp, scorpius, scorpio, thần nông"),
    (":crab:", "crab, hải sản, seafood, cua"),
    (":snake:", "snake, rắn"),
    (":turtle:", "turtle, già rồi, già cỗi, lớn tuổi, tuổi xế chiều, cây cao bóng cả, già lão, lão, rùa"),
    (":tropical_fish:", "tropical fish, cá nhiệt đới, cá biển, cá cảnh, fish"),
    (":fish:", "fish, hải sản, seafood, cá cảnh"),
    (":blowfish:", "blowfish, cá nóc, cá cảnh, fish"),
    (":dolphin:", "dolphin, cá heo"),
    (":whale:", "whale, cá voi"),
    (":whale2:", "whale2, cá voi, whale"),
    (":crocodile:", "crocodile, cá sấu"),
    (":leopard:", "leopard, con báo"),
    (":tiger2:", "tiger2"),
    (":water_buffalo:", "water buffalo, trâu, trâu nước, trâu cày"),
    (":ox:", "ox, trâu, kim ngưu, taurus, trâu rừng"),
    (":cow2:", "cow2, bò, cow"),
    (":dromedary_camel:", "dromedary camel, lạc đà, camel, lạc đà một bứu, bactrian camel, một bướu, 1 bướu"),
    (":camel:", "camel, lạc đà, lạc đà hai bứu, dromedary camel, hai bướu, 2 bướu"),
    (":elephant:", "elephant, voi"),
    (":goat:", "goat, ma kết, capricorn, capriconus, dê"),
    (":ram:", "ram, cừu, sheep, cừu đực"),
    (":sheep:", "sheep, cừu"),
    (":racehorse:", "racehorse, ngựa, horse"),
    (":pig2:", "pig2, heo, pig, lợn, trư bát giới"),
    (":rat:", "rat, chuột, mouse"),
    (":mouse2:", "mouse2, chuột, rat, mouse"),
    (":rooster:", "rooster, gà, chicken, gà trống"),
    (":turkey:", "turkey, gà tây"),
    (":dove_of_peace:", "dove of peace, hòa bình, peace, bồ câu, dove"),
    (":dog2:", "dog2"),
    (":poodle:", "poodle, chó, dog face, mặt chó, puppy, cún con, cờ hó"),
    (":cat2:", "cat2, mèo, cat, mặt mèo, miêu"),
    (":rabbit2:", "rabbit2, thỏ, rabbit"),
    (":chipmunk:", "chipmunk, sóc chuột"),
    (":feet:", "feet, dấu vết, paw print, móng vuốt, chân chó"),
    (":dragon:", "dragon, rồng"),
    (":dragon_face:", "dragon face, hình xăm, tha thu, tattoo, đi xăm, rồng, dragon"),
    (":cactus:", "cactus, sa mạc, desert, cây xương rồng, xương rồng"),
    (":christmas_tree:", "christmas tree, noel, giáng sinh, noen, christmas, xmas, cây thông noel, chrismas tree, cây thông giáng sinh, cây thông noen, cây thông"),
    (":evergreen_tree:", "evergreen tree, cây trường xanh"),
    (":deciduous_tree:", "deciduous tree, cây xanh, thiên nhiên, tree, cây rụng lá, deciduos tree"),
    (":palm_tree:", "palm tree, cây cọ"),
    (":seedling:", "seedling, mầm cây, chồi non, sprout, mùa xuân, spring, xuân sang, hạt giống, nảy mầm, mầm xanh"),
    (":herb:", "herb, cành lá, xanh mát, leaf, thảo dược, đông y, thuốc nam"),
    (":shamrock:", "shamrock, cỏ ba lá, cỏ 3 lá"),
    (":four_leaf_clover:", "four leaf clover, cỏ bốn lá, may mắn, lucky, chúc may mắn, good luck, hên, số đỏ, may quá, quá may, wá may, hên quá, hên wá, hên vl, số hưởng, quá hên, wá hên, hiển linh"),
    (":bamboo:", "bamboo, năm mới, new year, mùa xuân, spring, xuân sang, cắm hoa, pine decoration"),
    (":tanabata_tree:", "tanabata tree, năm mới, new year, mùa xuân, spring, xuân sang, cây nêu"),
    (":leaves:", "leaves, chém gió, trảm phong, wind, gió, mùa thu, autumn, thu vàng, thu qua, lá rơi, leaf fluttering in wind, lá rụng, rụng lá, rơi khẽ"),
    (":fallen_leaf:", "fallen leaf, lá vàng, lá già"),
    (":maple_leaf:", "maple leaf, mùa thu, autumn, thu vàng, thu qua, lá phong, lá thích"),
    (":ear_of_rice:", "ear of rice, lúa, rice, bông lúa, mùa vụ"),
    (":hibiscus:", "hibiscus, hoa dâm bụt, hoa đỏ, flower, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng, hè đến, hạ đến, hoa, blossom, bông dâm bụt"),
    (":sunflower:", "sunflower, hoa hướng dương, mặt trời, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng, hè đến, hạ đến, hoa, blossom, bông hướng dương"),
    (":rose:", "rose, hoa hồng, tặng hoa, lãng mạn, flower, lãng mạng, romance, romantic, hoa, blossom, bông hồng"),
    (":tulip:", "tulip, hoa tulip, cảm ơn, cám ơn, thank, thanks, thank you, tks, đa tạ, bông tulip"),
    (":blossom:", "blossom, hoa cúc, bông hoa, mùa xuân, spring, xuân sang, hoa"),
    (":cherry_blossom:", "cherry blossom, hoa anh đào, hoa hồng nhạt, flower, mùa xuân, spring, xuân sang, hoa, blossom, hoa đào, bông đào"),
    (":bouquet:", "bouquet, lãng mạng, romance, romantic, lãng mạn, đám cưới, wedding, lễ cưới, bó hoa, hoa cưới"),
    (":mushroom:", "mushroom, nấm"),
    (":chestnut:", "chestnut, hạt dẻ"),
    (":jack_o_lantern:", "jack o lantern, đèn bí ngô, jack-o-lantern, đèn bí đỏ"),
    (":shell:", "shell, ốc, spiral shell"),
    (":spider_web:", "spider web, ở bẩn, bụi bặm, dơ dáy, mạng nhện"),
    (":earth_americas:", "earth americas, bản đồ, map, thế gian, thế giới, châu mỹ, americas"),
    (":earth_africa:", "earth africa, trái đất, thế giới, toàn cầu, globe, earth, world, bản đồ, map, thế gian, châu phi, europe, africa, châu âu, địa trung hải, trung đông"),
    (":earth_asia:", "earth asia, australia, úc, bản đồ, map, thế gian, thế giới, châu á, asia, châu đại dương, asean, ấn độ dương"),
    (":full_moon:", "full moon, ông trăng, chị hằng, ông giăng, trăng tròn, trăng rằm, nguyệt lão"),
    (":waning_gibbous_moon:", "waning gibbous moon, trăng khuyết, crescent moon, trăng lưỡi liềm"),
    (":last_quarter_moon:", "last quarter moon, bán nguyệt cuối tháng"),
    (":waning_crescent_moon:", "waning crescent moon, trăng khuyết, crescent moon, trăng lưỡi liềm"),
    (":new_moon:", "new moon, trăng non"),
    (":waxing_crescent_moon:", "waxing crescent moon, trăng khuyết, crescent moon, trăng lưỡi liềm"),
    (":first_quarter_moon:", "first quarter moon, bán nguyệt đầu tháng"),
    (":moon:", "moon, trăng khuyết, crescent moon, trăng lưỡi liềm"),
    (":new_moon_with_face:", "new moon with face, trăng, moon, ông trăng, chị hằng, ông giăng, trăng tròn, full moon, trăng rằm, nguyệt lão"),
    (":full_moon_with_face:", "full moon with face, trăng, moon, ông trăng, chị hằng, ông giăng, trăng tròn, full moon, trăng rằm, nguyệt lão"),
    (":first_quarter_moon_with_face:", "first quarter moon with face, trăng, moon, trăng khuyết, crescent moon, trăng lưỡi liềm"),
    (":last_quarter_moon_with_face:", "last quarter moon with face, trăng, moon, trăng khuyết, crescent moon, trăng lưỡi liềm"),
    (":sun_with_face:", "sun with face, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng, hè đến, hạ đến, mặt trời, sun, nắng, rực rỡ, nóng, nực"),
    (":crescent_moon:", "crescent moon, mặt trăng, buổi tối, chúc ngủ ngon, night, trăng khuyết, trăng lưỡi liềm"),
    (":star:", "star, ngôi sao, đánh giá, nổi bật, favorite, sao 5 cánh, sao mai"),
    (":star2:", "star2, sao sáng, tỏa sáng, tuyệt, glowing star, bright, toả sáng, shining star, gold star, ngôi sao, star, sao 5 cánh, sao mai"),
    (":dizzy:", "dizzy, chóng mặt, ngôi sao bay, dizzy star, say, nhức đầu, chắc tôi chết, chắc tui chớt, hoa mắt, say sẩm"),
    (":sparkles:", "sparkles, lấp lánh, phép màu, mới mẻ, magic, shine, sparkle, lung linh, sáng chói, shining, glowing"),
    (":comet:", "comet, chúc may mắn, good luck, may mắn, lucky, hên, số đỏ, may quá, quá may, wá may, hên quá, hên wá, hên vl, số hưởng, quá hên, wá hên, hiển linh, sao chổi, shooting star, sao băng, wish upon a star, thiên thạch, sao rơi"),
    (":sunny:", "sunny, mặt trời, nắng, buổi sáng, sun, morning, rực rỡ, nóng, nực"),
    (":mostly_sunny:", "mostly sunny, nắng nhẹ, nhiều mây, sun behind small cloud, trời nhiều mây, sun behind cloud, trời đẹp, đẹp trời"),
    (":partly_sunny:", "partly sunny, mây, thời tiết, sun behind cloud, trời nhiều mây, trời đẹp, đẹp trời"),
    (":barely_sunny:", "barely sunny, trời nhiều mây, sun behind cloud, trời đẹp, đẹp trời"),
    (":partly_sunny_rain:", "partly sunny rain, trời mưa, umbrella with rain drops, mưa, mùa mưa, mát"),
    (":cloud:", "cloud, mây"),
    (":rain_cloud:", "rain cloud, trời mưa, mưa rào, rain, cloud with rain, lũ, ngập, thất thủ, lụt lội, umbrella with rain drops, mưa, mùa mưa, mát"),
    (":thunder_cloud_and_rain:", "thunder cloud and rain, giông, trời mưa, umbrella with rain drops, mưa, mùa mưa, mát"),
    (":lightning:", "lightning, sấm sét, giông"),
    (":zap:", "zap, tia chớp, nhanh, năng lượng, lightning, fast, sấm sét, tia sét, high voltage, sét, điện cao thế"),
    (":fire:", "fire, ngọn lửa, cháy, hot, xuất sắc, lit, lửa, muốn bùng cháy, lửa trại"),
    (":boom:", "boom, bùng nổ, va chạm, ấn tượng, collision, nổ, clollision, explode, impact, phát hoả, bùm"),
    (":snowflake:", "snowflake, bông tuyết, mùa đông, lạnh, winter, cold, noel, giáng sinh, noen, christmas, xmas, đông đến, mùa lạnh, tuyết rơi, rét, hoa tuyết"),
    (":snow_cloud:", "snow cloud, mùa đông, winter, đông đến, mùa lạnh, tuyết rơi, rét"),
    (":snowman_without_snow:", "snowman without snow, mùa đông, winter, đông đến, mùa lạnh, tuyết rơi, rét, người tuyết, snowman"),
    (":snowman:", "snowman, noel, giáng sinh, noen, christmas, xmas, mùa đông, winter, đông đến, mùa lạnh, tuyết rơi, rét, người tuyết"),
    (":wind_blowing_face:", "wind blowing face, chém gió, trảm phong, wind, gió"),
    (":dash:", "dash, chém gió, trảm phong, wind, gió, chạy, trốn, chuồn thôi, chuồn lẹ, chuồn mau, tẩu vi thượng sách, tẩu là thượng sách, biến mất, dashing, siêu tốc, biến đi, cút đi, đánh rắm, trung tiện"),
    (":tornado:", "tornado, gió lốc, lốc xoáy, gió giật, giông tố, lốc"),
    (":fog:", "fog, sương, foggy, sương mù, mù sương"),
    (":umbrella:", "umbrella, cây dù, ô dù"),
    (":umbrella_with_rain_drops:", "umbrella with rain drops, cây dù, ô dù, lũ, ngập, thất thủ, lụt lội, trời mưa, mưa, mùa mưa, mát"),
    (":droplet:", "droplet, giọt nước, giọt mưa, nước mắt"),
    (":sweat_drops:", "sweat drops, bắn tung toé, splashing, sweat, phun nước, bắn nước"),
    (":ocean:", "ocean, lũ, ngập, thất thủ, lụt lội, bãi biển, tắm biển, đi biển, ra biển, dạo biển, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, sóng, wave, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng"),
    (":green_apple:", "green apple, táo xanh"),
    (":apple:", "apple, táo đỏ, red apple"),
    (":pear:", "pear, lê"),
    (":tangerine:", "tangerine, quả cam, quýt, orange, cam"),
    (":lemon:", "lemon, quả chanh vàng, đắp mặt nạ, chanh"),
    (":banana:", "banana, quả chuối, chuối"),
    (":watermelon:", "watermelon, dưa hấu, dưa, melon"),
    (":grapes:", "grapes, nho, graves"),
    (":strawberry:", "strawberry, quả dâu tây, dâu"),
    (":melon:", "melon, dưa"),
    (":cherries:", "cherries, quả anh đào, cherry, anh đào"),
    (":peach:", "peach, quả đào, trái đào, đào tiên, ăn đào"),
    (":pineapple:", "pineapple, quả dứa, thơm, dứa, trái thơm, ăn thơm, quả thơm"),
    (":tomato:", "tomato, quả cà chua, đắp mặt nạ, cà chua"),
    (":eggplant:", "eggplant, già rồi, già cỗi, lớn tuổi, tuổi xế chiều, cây cao bóng cả, già lão, lão, cà tím"),
    (":hot_pepper:", "hot pepper, ớt, cay"),
    (":corn:", "corn, bắp, ngô, cùi bắp"),
    (":sweet_potato:", "sweet potato, khoai lang nướng, roasted sweet potato, khoai lang"),
    (":honey_pot:", "honey pot, ngọt, sweet, đắp mặt nạ, hũ mật ong, mật ong, sữa ong chúa"),
    (":bread:", "bread, bánh mì gối, bánh mì, sandwich"),
    (":cheese_wedge:", "cheese wedge, phô mai, pho mát, cheese, phó mát"),
    (":poultry_leg:", "poultry leg, ăn, eat, eating, đùi gà"),
    (":meat_on_bone:", "meat on bone"),
    (":fried_shrimp:", "fried shrimp, tôm chiên, tôm, ăn, eat, eating, hải sản, seafood, fired shrimp, tempura"),
    (":egg:", "egg, trứng"),
    (":hamburger:", "hamburger, bánh mì kẹp thịt, burger, ăn, eat, eating, hăm bơ gơ"),
    (":fries:", "fries, khoai tây chiên, french fries, ăn, eat, eating, french fires"),
    (":hotdog:", "hotdog, xúc xích kẹp bánh mì, hot dog"),
    (":pizza:", "pizza, bánh pizza, ăn, eat, eating"),
    (":spaghetti:", "spaghetti, ăn, eat, eating, mỳ ý"),
    (":taco:", "taco, bánh taco"),
    (":burrito:", "burrito, bánh cuộn"),
    (":ramen:", "ramen, mì, phở, bún, tô mì nóng, steaming bowl, noodles, pho, tô mì, mì gói, mì gõ, mì cay, soba, udon, mì ăn liền, mì hoành thánh, mì quảng, mì tôm, mì nhật, mì hàn, mì trứng, miến, hủ tiếu"),
    (":stew:", "stew, nồi lẩu, canh, súp, pot of food, hotpot, ăn canh, nấu canh, nồi canh, món canh, ăn lẩu, nấu lẩu, món lẩu"),
    (":fish_cake:", "fish cake, chả cá xoắn, fish cake with swirl, fishcake, narutomaki, chả cá lốc xoáy"),
    (":sushi:", "sushi, hải sản, nhật bản, seafood"),
    (":bento:", "bento, hộp cơm, cơm trưa văn phòng, bento box, lunch, cơm hộp, cơm văn phòng, cơm phần"),
    (":curry:", "curry, cơm cà ri, cơm đĩa, curry rice, cơm, cooked rice, bát cơm, chén cơm, dĩa cơm"),
    (":rice_ball:", "rice ball, cơm nắm, onigiri"),
    (":rice:", "rice, bát cơm, cơm trắng, cooked rice, cơm, chén cơm, dĩa cơm"),
    (":rice_cracker:", "rice cracker, bánh gạo, senbei"),
    (":oden:", "oden, xiên que, đồ nướng, món nướng"),
    (":dango:", "dango, kẹo hồ lô"),
    (":shaved_ice:", "shaved ice, ăn, eat, eating, đá bào, kachang"),
    (":ice_cream:", "ice cream, kem"),
    (":icecream:", "icecream, kem ốc quế, kem, soft ice cream, ăn, eat, eating, ice cream"),
    (":cake:", "cake, bánh kem, bánh ngọt, shortcake, ngọt, sweet, ăn, eat, eating, miếng bánh"),
    (":birthday:", "birthday, bánh sinh nhật, chúc mừng sinh nhật, birthday cake, happy birthday, hpbd, cmsn, sinh nhật, sinh nhật vui vẻ, sinh nhật dzui dzẻ, sinh nhật zui zẻ"),
    (":custard:", "custard, ăn, eat, eating, bánh trứng sữa"),
    (":candy:", "candy, kẹo ngọt, ngọt, sweet, kẹo"),
    (":lollipop:", "lollipop, ngọt, sweet, ăn, eat, eating, kẹo mút"),
    (":chocolate_bar:", "chocolate bar, sô cô la, ăn, eat, eating, socola, chocolat, súc cù là, quà tặng tình yêu, ribbon heart, valentine, lễ tình nhân, lễ tình yêu, kỉ niệm"),
    (":popcorn:", "popcorn, bắp rang"),
    (":doughnut:", "doughnut, bánh rán vòng, donut, bánh vòng, donuts"),
    (":cookie:", "cookie, bánh quy, ăn, eat, eating"),
    (":beer:", "beer, bia, cốc bia, nhậu, mug, uống, drink, drinking, bung lụa, xõa, bê xê lết, tửu lượng, mở tiệc, party, pạc ty, rửa thôi, tiệc mừng, tiệc tùng"),
    (":beers:", "beers, cụng ly bia, chúc mừng, zô, cheers, uống, drink, drinking, bung lụa, xõa, bê xê lết, cụng ly, clinking beer mugs, dzo, 100%, trăm phần trăm, cạn ly, cạn li, cụng li, nhậu, lai rai, giao lưu, nâng cốc, giao hữu, confetti ball, ăn mừng, tưng bừng, hoành tráng"),
    (":wine_glass:", "wine glass, rượu vang, ly rượu, uống, drink, drinking, bung lụa, xõa, bê xê lết, rượu, wine"),
    (":cocktail:", "cocktail, đồ uống, cocktail glass, uống, drink, drinking, bung lụa, xõa, bê xê lết, cốc tai"),
    (":tropical_drink:", "tropical drink, nước ép nhiệt đới, cocktail, uống, drink, drinking, bung lụa, xõa, bê xê lết, thức uống nhiệt đới, đồ uống, nước trái cây, sinh tố"),
    (":champagne:", "champagne, sâm panh, khai tiệc, ăn mừng, celebrate, uống, drink, drinking, sâm banh"),
    (":sake:", "sake, uống, drink, drinking, sa kê"),
    (":tea:", "tea, trà xanh, trà nóng, thưởng trà, matcha, cup, uống, drink, drinking, tách trà, teacup, trà đạo, uống trà"),
    (":coffee:", "coffee, cà phê, tách trà, giải lao, cafe, hot drink, uống, drink, drinking, hot beverage"),
    (":baby_bottle:", "baby bottle, bình sữa, bỉm sữa, bú sữa, uống sữa"),
    (":fork_and_knife:", "fork and knife, dụng cụ ăn uống, nhà hàng, quán ăn, đồ dùng ăn uống, nĩa"),
    (":knife_fork_plate:", "knife fork plate, bàn ăn, dao dĩa, bữa ăn, fork knife plate, dining, dụng cụ ăn uống, fork and knife, nhà hàng, quán ăn, đồ dùng ăn uống, nĩa"),
    (":soccer:", "soccer, bóng đá, thể thao, soccer ball, football, bóng, banh, sport, túc cầu, đá banh, đá bóng"),
    (":basketball:", "basketball, bóng rổ, thể thao, sport, hoop"),
    (":football:", "football, bóng, banh, bóng bầu dục, american football"),
    (":baseball:", "baseball, bóng, banh, thể thao, sport, bóng chày"),
    (":tennis:", "tennis, thể thao, sport, quần vợt, racquet, ball"),
    (":volleyball:", "volleyball, bóng, banh, bóng chuyền"),
    (":rugby_football:", "rugby football"),
    (":8ball:", "8ball, thể thao, sport, bi a, billiards, bi da, ba băng"),
    (":golf:", "golf, thể thao, sport, gôn"),
    (":golfer:", "golfer, gôn, golf"),
    (":table_tennis_paddle_and_ball:", "table tennis paddle and ball, bóng bàn, table tennis, thể thao, sport"),
    (":badminton_racquet_and_shuttlecock:", "badminton racquet and shuttlecock, cầu lông, badminton, thể thao, sport"),
    (":ice_hockey_stick_and_puck:", "ice hockey stick and puck, hockey trên băng, ice hockey"),
    (":field_hockey_stick_and_ball:", "field hockey stick and ball, hockey"),
    (":cricket_bat_and_ball:", "cricket bat and ball, cricket"),
    (":ski:", "ski, thể thao, sport, mùa đông, winter, đông đến, mùa lạnh, tuyết rơi, rét, trượt tuyết, skis, ski gear"),
    (":skier:", "skier, mùa đông, winter, đông đến, mùa lạnh, tuyết rơi, rét, trượt tuyết, skis, ski gear"),
    (":snowboarder:", "snowboarder, thể thao, sport, trượt ván, ván trượt"),
    (":ice_skate:", "ice skate, trượt băng"),
    (":bow_and_arrow:", "bow and arrow, cung tên, bắn cung, thể thao, sport, bow"),
    (":fishing_pole_and_fish:", "fishing pole and fish, cần câu, fishing pole, fishing rods, câu cá, thả thính"),
    (":rowboat:", "rowboat, tắm biển, đi biển, ra biển, dạo biển, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, thuyền mái chèo, xuồng, ghe"),
    (":swimmer:", "swimmer, lũ, ngập, thất thủ, lụt lội, tắm biển, đi biển, ra biển, dạo biển, thể thao, sport, bơi, swim"),
    (":surfer:", "surfer, lũ, ngập, thất thủ, lụt lội, tắm biển, đi biển, ra biển, dạo biển, thể thao, sport, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng, hè đến, hạ đến, lướt sóng, lướt ván"),
    (":bath:", "bath, tắm"),
    (":person_with_ball:", "person with ball, bóng rổ, basketball, hoop"),
    (":weight_lifter:", "weight lifter, cử tạ, cơ bắp, bicep, tập thể hình, tập tạ, tập gym, khỏe, mạnh mẽ"),
    (":bicyclist:", "bicyclist, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, đi xe đạp, cyclist, tập xe đạp"),
    (":mountain_bicyclist:", "mountain bicyclist, xe, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, xe đạp địa hình, mountain biker, mtb, xe đạp băng đồng, xe đạp leo núi"),
    (":horse_racing:", "horse racing, thể thao, sport, đua ngựa"),
    (":man_in_business_suit_levitating:", "man in business suit levitating, bận vest, suit, tuxedo, trang trọng, lịch sự, cool, kool, bảnh, ngầu, kul, cá tính, phong cách, quen với điều đó đi, nổi tiếng, nổi bật"),
    (":trophy:", "trophy, cúp vô địch, thành tích, giải thưởng, win, award, số một, hạng nhất, số dzách, giỏi, xứng đáng, hạng 1, vĩ đại, vinh quang, huy hoàng"),
    (":running_shirt_with_sash:", "running shirt with sash, áo chạy bộ, running shirt, áo thi đấu, áo tập"),
    (":sports_medal:", "sports medal, huy chương, huân chương, medal"),
    (":medal:", "medal, huy chương, huân chương"),
    (":reminder_ribbon:", "reminder ribbon, ruy băng, ribbon"),
    (":rosette:", "rosette, ruy băng, ribbon"),
    (":ticket:", "ticket, vé"),
    (":admission_tickets:", "admission tickets, vé, ticket"),
    (":performing_arts:", "performing arts, sân khấu, vở kịch, đóng kịch, hài kịch, bi kịch"),
    (":art:", "art, bút, pen, bảng màu, artist palette, pha màu, hoạ sĩ, vẽ"),
    (":circus_tent:", "circus tent, rạp xiếc"),
    (":microphone:", "microphone, micro, hát karaoke, thu âm, sing, âm nhạc, ca nhạc, karaoke, hát, míc, idol"),
    (":headphones:", "headphones, tai nghe, nghe nhạc, headphone, audio, âm nhạc, ca nhạc, tai phone"),
    (":musical_score:", "musical score, âm nhạc, ca nhạc, bản nhạc"),
    (":musical_keyboard:", "musical keyboard, âm nhạc, ca nhạc, organ, piano"),
    (":saxophone:", "saxophone, âm nhạc, ca nhạc, sax"),
    (":trumpet:", "trumpet, âm nhạc, ca nhạc"),
    (":guitar:", "guitar, âm nhạc, ca nhạc, ghi ta"),
    (":violin:", "violin, âm nhạc, ca nhạc, violon"),
    (":clapper:", "clapper, bảng quay phim, điện ảnh, clapper board, movie"),
    (":video_game:", "video game, tay cầm chơi game, trò chơi, controller, tay cầm"),
    (":space_invader:", "space invader, quái vật, monster, ngoài hành tinh, alien"),
    (":dart:", "dart, mục tiêu, hồng tâm, chính xác, bullseye, target, goal, trúng, direct hit"),
    (":game_die:", "game die, chúc may mắn, good luck, may mắn, lucky, hên, số đỏ, may quá, quá may, wá may, hên quá, hên wá, hên vl, số hưởng, quá hên, wá hên, hiển linh, cờ bạc, gambling, casino, đánh bạc, hên xui, ngẫu nhiên, xúc xắc, game dice"),
    (":slot_machine:", "slot machine, 777, chúc may mắn, good luck, may mắn, lucky, hên, số đỏ, may quá, quá may, wá may, hên quá, hên wá, hên vl, số hưởng, quá hên, wá hên, hiển linh, cờ bạc, gambling, casino, đánh bạc, hên xui, ngẫu nhiên, máy đánh bạc"),
    (":bowling:", "bowling, thể thao, sport"),
    (":car:", "car, xe hơi, ô tô, di chuyển, automobile, xe, xe ô tô, ôtô con"),
    (":taxi:", "taxi, xe taxi, ta xi"),
    (":blue_car:", "blue car, xe, xe du lịch, recreational vehicle, xe jeep, suv, rv, xe ô tô, automobile, car, xe hơi, ôtô con"),
    (":bus:", "bus, xe, xe khách, xe đò, đi xe, xe buýt"),
    (":trolleybus:", "trolleybus, ô tô điện, tàu điện, tram, streetcar, trolley"),
    (":racing_car:", "racing car, xe hơi đua, công thức một, công thức 1, công thức i, ô tô đua, Formula One, thể thức 1, f1"),
    (":police_car:", "police car, 113, xe cảnh sát, xe công an, xe tuần tra, cảnh sát, công an, pikachu, đi tù, bị bắt, bị tóm"),
    (":ambulance:", "ambulance, 115, xe cấp cứu, cứu thương"),
    (":fire_engine:", "fire engine, 114, xe cứu hoả, xe chữa cháy, cứu hỏa, chữa cháy"),
    (":minibus:", "minibus, xe, xe khách, xe đò, đi xe, xe buýt nhỏ"),
    (":truck:", "truck, xe, xe giao hàng, delivery truck, xe tải, xe chở hàng, ôtô tải"),
    (":articulated_lorry:", "articulated lorry, xe, xe công te nơ, đầu kéo, rờ mọc, xe giao hàng, delivery truck, xe tải, xe chở hàng, ôtô tải"),
    (":tractor:", "tractor, máy cày"),
    (":racing_motorcycle:", "racing motorcycle, xe moto, xe mô tô, môtô, phân khối lớn, motorcycle"),
    (":bike:", "bike, xe đạp, thể thao, bicycle, xe"),
    (":rotating_light:", "rotating light, đèn xoay, police cars revolving light, đèn quay, báo động, có biến"),
    (":oncoming_police_car:", "oncoming police car, 113, xe cảnh sát, police car, xe công an, xe tuần tra, cảnh sát, công an, pikachu, đi tù, bị bắt, bị tóm"),
    (":oncoming_bus:", "oncoming bus, xe, xe khách, xe đò, đi xe, xe buýt, bus"),
    (":oncoming_automobile:", "oncoming automobile, xe, xe ô tô, automobile, car, xe hơi, ôtô con"),
    (":oncoming_taxi:", "oncoming taxi, ta xi, taxi"),
    (":aerial_tramway:", "aerial tramway, cáp treo, mountain cableway"),
    (":mountain_cableway:", "mountain cableway, cáp treo, aerial tramway"),
    (":suspension_railway:", "suspension railway, đường sắt, railway, đường ray, đường sắt trên cao, supension railway, xe lửa trên cao, tàu hoả trên cao"),
    (":railway_car:", "railway car, xe đường sắt"),
    (":train:", "train, tàu điện, tram, streetcar, trolley, đường sắt đô thị, light rail"),
    (":monorail:", "monorail, đường sắt, railway, đường ray, đường sắt trên cao, supension railway, xe lửa trên cao, tàu hoả trên cao, đường ray đơn"),
    (":bullettrain_side:", "bullettrain side, đường sắt, railway, đường ray, xe lửa, train, tàu hỏa, đi tàu, tàu tốc hành, high-speed train, đầu tàu, locomotive, đầu máy"),
    (":bullettrain_front:", "bullettrain front, đường sắt, railway, đường ray, xe lửa, train, tàu hỏa, đi tàu, tàu tốc hành, high-speed train, đầu tàu, locomotive, đầu máy"),
    (":light_rail:", "light rail, tàu điện, tram, streetcar, trolley"),
    (":mountain_railway:", "mountain railway, tàu qua hầm, tàu anh qua núi"),
    (":steam_locomotive:", "steam locomotive, đường sắt, railway, đường ray, xe lửa, train, tàu hỏa, đi tàu, đầu tàu, locomotive, đầu máy"),
    (":train2:", "train2, đường sắt, railway, đường ray, xe lửa, train, tàu hỏa, đi tàu"),
    (":metro:", "metro, đường sắt, railway, đường ray, tàu điện ngầm"),
    (":tram:", "tram, đường sắt, railway, đường ray, ô tô điện, trolleybus, tàu điện, streetcar, trolley, đường sắt đô thị, light rail"),
    (":station:", "station, ga tàu hỏa, ga xe lửa, ga"),
    (":helicopter:", "helicopter, trực thăng, máy bay lên thẳng"),
    (":small_airplane:", "small airplane, máy bay nhỏ, tiểu phi cơ, light aircraft, chuyên cơ, máy bay, airplane, aeroplane, phi cơ"),
    (":airplane:", "airplane, máy bay, du lịch, công tác, travel, flight, aeroplane, phi cơ"),
    (":airplane_departure:", "airplane departure, cất cánh, departure, máy bay, airplane, aeroplane, phi cơ"),
    (":airplane_arriving:", "airplane arriving, hạ cánh, arriving, máy bay, airplane, aeroplane, phi cơ"),
    (":boat:", "boat, tắm biển, đi biển, ra biển, dạo biển, tàu buồm, sailboat, thuyền buồm"),
    (":motor_boat:", "motor boat, cano, speed boat, thuyền cao tốc, tàu cao tốc"),
    (":speedboat:", "speedboat, tắm biển, đi biển, ra biển, dạo biển, cano, speed boat, thuyền cao tốc, tàu cao tốc, Motor Boat"),
    (":ferry:", "ferry, đi phà, qua phà"),
    (":passenger_ship:", "passenger ship, du thuyền, tàu thủy, ship, tàu biển"),
    (":rocket:", "rocket, tên lửa, phóng, tăng tốc, triển khai, launch, fast, hoả tiễn, rốc két"),
    (":satellite:", "satellite, vệ tinh"),
    (":seat:", "seat, ghế"),
    (":anchor:", "anchor, mũi neo, mỏ neo"),
    (":construction:", "construction, xây dựng, công trường, công trường xây dựng"),
    (":fuelpump:", "fuelpump, trạm xăng, fuel pump, cây xăng"),
    (":busstop:", "busstop, trạm xe buýt, bus stop"),
    (":vertical_traffic_light:", "vertical traffic light, đèn giao thông, traffic light, đèn đỏ, đèn xanh, đèn vàng"),
    (":traffic_light:", "traffic light, đèn giao thông, đèn đỏ, đèn xanh, đèn vàng"),
    (":checkered_flag:", "checkered flag, đích đến, squared katakana koko, here, điểm đến, destination, về đích, chequered flag"),
    (":ship:", "ship, tàu thủy, tàu biển"),
    (":ferris_wheel:", "ferris wheel, vòng đu quay"),
    (":roller_coaster:", "roller coaster, tàu lượn"),
    (":carousel_horse:", "carousel horse, đu quay, ngựa gỗ"),
    (":building_construction:", "building construction, xây dựng, công trường"),
    (":foggy:", "foggy"),
    (":tokyo_tower:", "tokyo tower, tháp tokyo, tokyo"),
    (":factory:", "factory, nhà máy, xí nghiệp, công xưởng, khu công nghiệp, kcn"),
    (":fountain:", "fountain, đài phun nước"),
    (":rice_scene:", "rice scene, tết trung thu, moon ceremony, harvest moon, mid-autumn festival"),
    (":mountain:", "mountain, núi"),
    (":snow_capped_mountain:", "snow capped mountain, núi, mountain"),
    (":mount_fuji:", "mount fuji, núi, mountain, núi phú sĩ"),
    (":volcano:", "volcano, núi, mountain, núi lửa"),
    (":japan:", "japan, nhật bản, map of japan, phù tang, nước nhật, bên nhật, ở nhật, xuất xứ nhật, hàng nhật"),
    (":camping:", "camping, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, lều, tent, cắm trại"),
    (":tent:", "tent, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng, hè đến, hạ đến, lều, cắm trại, camping"),
    (":national_park:", "national park, vườn quốc gia, công viên quốc gia, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch"),
    (":motorway:", "motorway, xa lộ, motormay, đường cao tốc"),
    (":railway_track:", "railway track, đường sắt, railway, đường ray"),
    (":sunrise:", "sunrise, lũ, ngập, thất thủ, lụt lội, bãi biển, tắm biển, đi biển, ra biển, dạo biển, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch, dậy sớm, get up early, mùa hè, summer, mùa hạ, hè tới, hạ tới, mùa nắng"),
    (":sunrise_over_mountains:", "sunrise over mountains, dậy sớm, get up early, mặt trời mọc, sunrise, bình minh, mặt trời mọc trên núi, sunrise over mountain, bình minh trên núi"),
    (":desert:", "desert, sa mạc"),
    (":beach_with_umbrella:", "beach with umbrella, cây dù, ô dù, bãi biển, tắm biển, đi biển, ra biển, dạo biển, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch"),
    (":desert_island:", "desert island, lũ, ngập, thất thủ, lụt lội, đảo hoang, hoang đảo, island, bãi biển"),
    (":city_sunrise:", "city sunrise, thành phố, phố thị, mặt trời lặn, sunset, hoàng hôn, trời chiều"),
    (":city_sunset:", "city sunset, thành phố, phố thị, chạng vạng, cityscape at dusk, twilight, mặt trời lặn, sunset, hoàng hôn, trời chiều"),
    (":cityscape:", "cityscape, thành phố, phố thị"),
    (":night_with_stars:", "night with stars, thành phố, phố thị, đêm thành phố, đêm đầy sao, starry"),
    (":bridge_at_night:", "bridge at night, lãng mạng, romance, romantic, lãng mạn, cây cầu, cầu sông hàn, bridge"),
    (":milky_way:", "milky way, dải ngân hà, sông ngân hà"),
    (":stars:", "stars, chúc may mắn, good luck, may mắn, lucky, hên, số đỏ, may quá, quá may, wá may, hên quá, hên wá, hên vl, số hưởng, quá hên, wá hên, hiển linh, sao chổi, shooting star, sao băng, wish upon a star, thiên thạch, sao rơi"),
    (":sparkler:", "sparkler, năm mới, new year, mùa xuân, spring, xuân sang, chúc mừng, confetti ball, ăn mừng, tưng bừng, hoành tráng, pháo hoa, fireworks, pháo bông"),
    (":fireworks:", "fireworks, năm mới, new year, mùa xuân, spring, xuân sang, chúc mừng, confetti ball, ăn mừng, tưng bừng, hoành tráng, pháo hoa, pháo bông"),
    (":rainbow:", "rainbow, cầu vồng, tươi sáng, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch"),
    (":house_buildings:", "house buildings, khu nhà"),
    (":european_castle:", "european castle, đại gia, nhà giàu, giàu rồi, giàu quá, giàu lắm, giàu wá, giàu cực kì, nứt đố đổ vách, di tích, di sản, classical building, lâu đài, castle"),
    (":japanese_castle:", "japanese castle, di tích, di sản, classical building, lâu đài, european castle, castle, lâu đài nhật bản"),
    (":stadium:", "stadium, sân vận động"),
    (":statue_of_liberty:", "statue of liberty, united states, usa, nước mỹ, hoa kỳ, cờ mỹ, bên mỹ, ở mỹ, xuất xứ mỹ, ở mẽo, bên mẽo, hàng mỹ, hàng mẽo, tự do, new york, thiên thần, angel, vô tội, innocent, thánh"),
    (":house:", "house, ngôi nhà, về nhà, home, house building, nhà phố, ở nhà, mái nhà"),
    (":house_with_garden:", "house with garden, nhà vườn, nhà quê, ngôi nhà, house building, home, nhà phố, về nhà, ở nhà, mái nhà"),
    (":derelict_house_building:", "derelict house building, nhà hoang, derelict, bỏ hoang, hoang phế"),
    (":office:", "office, tòa nhà, công ty, văn phòng, office building, company, công sở, cơ quan, ủy ban, trụ sở"),
    (":department_store:", "department store, trung tâm mua sắm, mall, trung tâm thương mại"),
    (":post_office:", "post office, bưu điện, european post office, bưu cục, bưu điện nhật bản, japanese post office, bưu cục nhật bản"),
    (":european_post_office:", "european post office, bưu điện, post office, bưu cục"),
    (":hospital:", "hospital, bệnh viện, nhà thương"),
    (":bank:", "bank, ngân hàng, gửi tiết kiệm"),
    (":hotel:", "hotel, khách sạn, nhà nghỉ"),
    (":convenience_store:", "convenience store, cửa hàng tiện lợi, tạp hoá, bách hoá"),
    (":school:", "school, trường học, đi học, trường"),
    (":love_hotel:", "love hotel, 419, khách sạn tình yêu, tình một đêm"),
    (":wedding:", "wedding, đám cưới, lễ cưới"),
    (":classical_building:", "classical building, di tích, di sản"),
    (":church:", "church, nhà thờ"),
    (":mosque:", "mosque, nhà thờ hồi giáo, nhà thờ, church, hồi giáo, muslin, đạo hồi"),
    (":synagogue:", "synagogue, nhà thờ do thái, giáo đường do thái, hội đạo do thái, nhà thờ, church"),
    (":kaaba:", "kaaba, thánh đường hồi giáo, mecca, thánh địa hồi giáo, hồi giáo, muslin, đạo hồi"),
    (":shinto_shrine:", "shinto shrine, di tích, di sản, classical building"),
    (":watch:", "watch, chậm chạp, chậm như sên, chậm quá đi, đang chờ, tới lâu rồi, chờ nãy giờ, chờ lâu quá, chờ lâu muốn, lâu quá, lâu wá, lâu thế, lâu ơi là lâu, nhanh lên, lẹ lên, sắp tới giờ, sắp hết hạn, sắp hết giờ, gần tới giờ, trễ giờ, trễ bây giờ, chờ xíu, chờ một tí, chờ chút, một tí thôi"),
    (":iphone:", "iphone, điện thoại, di động, nhắn tin, mobile phone, smartphone, selfie, selfi, tự sướng, sống ảo, gọi điện, telephone, call me, gọi cho, nhớ gọi, chờ cuộc gọi, liên lạc, chờ tin, smart phone, dd, điện thoại thông minh"),
    (":calling:", "calling, gọi điện, telephone, call me, gọi cho, nhớ gọi, chờ cuộc gọi, liên lạc, chờ tin, xin số, cuộc gọi đi, gọi đi"),
    (":computer:", "computer, máy tính xách tay, laptop, làm việc, code, máy vi tính, personal computer, pc, desktop, vi tính"),
    (":keyboard:", "keyboard, bàn phím, gõ phím, typing, key board"),
    (":desktop_computer:", "desktop computer, máy tính để bàn, màn hình, desktop, monitor, máy vi tính, personal computer, pc, vi tính"),
    (":printer:", "printer, máy in"),
    (":three_button_mouse:", "three button mouse, chuột máy tính, computer mouse, cursor"),
    (":trackball:", "trackball, con lăn"),
    (":joystick:", "joystick, video game, tay cầm"),
    (":compression:", "compression, máy nén, nén file"),
    (":minidisc:", "minidisc, đĩa mini"),
    (":floppy_disk:", "floppy disk, đĩa mềm"),
    (":cd:", "cd, đĩa quang, optical disk, vcd, cd rom, đĩa game"),
    (":dvd:", "dvd"),
    (":vhs:", "vhs, băng video, videocassette"),
    (":camera:", "camera, máy ảnh, chụp hình, photo, selfie, selfi, tự sướng, sống ảo"),
    (":camera_with_flash:", "camera with flash, máy ảnh, camera, chụp hình"),
    (":video_camera:", "video camera, máy quay phim, movie camera, quay phim"),
    (":movie_camera:", "movie camera, điện ảnh, clapper board"),
    (":film_projector:", "film projector, máy chiếu phim, điện ảnh, clapper board"),
    (":film_frames:", "film frames, cuộn phim, phim máy ảnh"),
    (":telephone_receiver:", "telephone receiver, ống nghe, gọi điện, liên hệ, phone receiver, call, telephone, call me, gọi cho, nhớ gọi, chờ cuộc gọi, liên lạc, chờ tin"),
    (":phone:", "phone, điện thoại bàn, gọi điện, telephone, call, call me, gọi cho, nhớ gọi, chờ cuộc gọi, liên lạc, chờ tin"),
    (":pager:", "pager, máy nhắn tin"),
    (":fax:", "fax, fax machine"),
    (":tv:", "tv, ti vi, television, truyền hình"),
    (":radio:", "radio, phát thanh"),
    (":studio_microphone:", "studio microphone, thu âm, record, micro, microphone, karaoke, hát, míc, idol"),
    (":level_slider:", "level slider, công tắc trượt, thanh trượt, slider"),
    (":control_knobs:", "control knobs, dj, núm vặn"),
    (":stopwatch:", "stopwatch, đồng hồ bấm giờ, thời gian, timer"),
    (":timer_clock:", "timer clock, đếm ngược, hẹn giờ, định thời"),
    (":alarm_clock:", "alarm clock, đồng hồ báo thức, nhắc hẹn, giờ, reminder, đang chờ, tới lâu rồi, chờ nãy giờ, chờ lâu quá, chờ lâu muốn, lâu quá, lâu wá, lâu thế, lâu ơi là lâu, nhanh lên, lẹ lên, sắp tới giờ, sắp hết hạn, sắp hết giờ, gần tới giờ, trễ giờ, trễ bây giờ, chờ xíu, chờ một tí, chờ chút, một tí thôi, một lát thôi, một chút thôi, một xíu thôi"),
    (":mantelpiece_clock:", "mantelpiece clock, đồng hồ, watch"),
    (":hourglass_flowing_sand:", "hourglass flowing sand, đồng hồ cát, chờ đợi, tự xóa, hourglass, waiting, chậm chạp, chậm như sên, chậm quá đi, đang chờ, tới lâu rồi, chờ nãy giờ, chờ lâu quá, chờ lâu muốn, lâu quá, lâu wá, lâu thế, lâu ơi là lâu, nhanh lên, lẹ lên, sắp tới giờ, sắp hết hạn, sắp hết giờ, gần tới giờ, trễ giờ, trễ bây giờ, chờ xíu, chờ một tí, chờ chút, một tí thôi"),
    (":hourglass:", "hourglass, đồng hồ cát, đồng hồ, watch"),
    (":satellite_antenna:", "satellite antenna, chảo vệ tinh"),
    (":battery:", "battery, pin"),
    (":electric_plug:", "electric plug, phích cắm điện"),
    (":bulb:", "bulb, bóng đèn, ý tưởng, sáng kiến, light bulb, idea, cách giải quyết, giải pháp"),
    (":flashlight:", "flashlight, đèn pin, electric light"),
    (":candle:", "candle, lãng mạng, romance, romantic, lãng mạn, nến"),
    (":wastebasket:", "wastebasket, giỏ rác"),
    (":oil_drum:", "oil drum, thùng dầu"),
    (":money_with_wings:", "money with wings, mất tiền, tiền mất, hết tiền, trắng tay, đói, tiếc tiền, nghèo, mất hết, sạt nghiệp"),
    (":dollar:", "dollar, đô la"),
    (":yen:", "yen, đồng yên"),
    (":euro:", "euro, đồng euro"),
    (":pound:", "pound, bảng anh"),
    (":moneybag:", "moneybag, đại gia, nhà giàu, giàu rồi, giàu quá, giàu lắm, giàu wá, giàu cực kì, nứt đố đổ vách, túi tiền, money bag, ngân quỹ"),
    (":credit_card:", "credit card, thẻ tín dụng, thẻ atm, thẻ ngân hàng, cà thẻ, dùng thẻ, qua thẻ, bằng thẻ"),
    (":gem:", "gem, đại gia, nhà giàu, giàu rồi, giàu quá, giàu lắm, giàu wá, giàu cực kì, nứt đố đổ vách, chúc may mắn, good luck, may mắn, lucky, hên, số đỏ, may quá, quá may, wá may, hên quá, hên wá, hên vl, số hưởng, quá hên, wá hên, hiển linh"),
    (":scales:", "scales, cán cân, công lý, công bằng, bình đẳng, thiên bình, libra"),
    (":wrench:", "wrench, cờ lê, chìa vặn, mỏ lết"),
    (":hammer:", "hammer, búa"),
    (":hammer_and_pick:", "hammer and pick, cuốc chim, pickaxe, pickax, pick-axe, đối đầu, vs, solo, so sánh, đọ sức, so tài, búa, hammer"),
    (":hammer_and_wrench:", "hammer and wrench, đối đầu, vs, solo, so sánh, đọ sức, so tài, búa, hammer, cờ lê, wrench, chìa vặn, mỏ lết"),
    (":pick:", "pick, cuốc chim, pickaxe, pickax, pick-axe"),
    (":nut_and_bolt:", "nut and bolt, bu lông, đai ốc"),
    (":gear:", "gear, bánh răng"),
    (":chains:", "chains, liên kết, link, chain, hyperlink, sợi xích, xích lại"),
    (":gun:", "gun, súng lục, pistol, súng ngắn, súng, hàng nóng"),
    (":bomb:", "bomb, đang chờ, tới lâu rồi, chờ nãy giờ, chờ lâu quá, chờ lâu muốn, lâu quá, lâu wá, lâu thế, lâu ơi là lâu, nhanh lên, lẹ lên, sắp tới giờ, sắp hết hạn, sắp hết giờ, gần tới giờ, trễ giờ, trễ bây giờ, chờ xíu, chờ một tí, chờ chút, một tí thôi, một lát thôi, một chút thôi, một xíu thôi"),
    (":hocho:", "hocho, dao, knife, chém, hàng lạnh"),
    (":dagger_knife:", "dagger knife, kiếm, dagger, sword, dao găm"),
    (":crossed_swords:", "crossed swords, song kiếm, song đấu, giao đấu, duelist, hình xăm, tha thu, tattoo, đi xăm, đối đầu, vs, solo, so sánh, đọ sức, so tài"),
    (":shield:", "shield, khiên"),
    (":smoking:", "smoking, hút thuốc, thuốc lá, hút rất nhiều thuốc, hút nhiều thuốc"),
    (":skull_and_crossbones:", "skull and crossbones, cảnh báo, warning, nguy hiểm, cẩn thận, chú ý, đầu lâu, skull, có độc, chết người"),
    (":coffin:", "coffin, quan tài, chôn cất, trại hòm"),
    (":funeral_urn:", "funeral urn, tro cốt, hũ hài cốt, quan tài, coffin, chôn cất, trại hòm"),
    (":amphora:", "amphora, vò nước, vò 2 quai, vò hai quai, bảo bình, aquarius"),
    (":crystal_ball:", "crystal ball, cầu tiên tri"),
    (":prayer_beads:", "prayer beads, tràng hạt, chuỗi hạt, tụng kinh, tụng niệm, cầu nguyện, pray, nguyện cầu, cầu xin, làm ơn, năn nỉ, please, plz"),
    (":barber:", "barber, tiệm hớt tóc, barber pole, barber shop, tiệm cắt tóc"),
    (":alembic:", "alembic, nồi chưng, nồi cất"),
    (":telescope:", "telescope, kính viễn vọng, thiên văn"),
    (":microscope:", "microscope, kính hiển vi, kiếng hiển vi"),
    (":hole:", "hole, hố, cặm bẫy, trap"),
    (":pill:", "pill, thuốc"),
    (":syringe:", "syringe, kim tiêm, tiêm chủng, chích ngừa, chích, mũi tiêm"),
    (":thermometer:", "thermometer, nhiệt độ, nhiệt kế, sốt cao, cặp nhiệt độ, sốt"),
    (":label:", "label, giá tiền, name tag, gắn kèm"),
    (":bookmark:", "bookmark, đánh dấu trang"),
    (":toilet:", "toilet, đi vệ sinh, mắc ị, mắc ỉa, đại tiện, tiểu tiện, wc, water closet, toalet, toa let, bồn cầu, bệ xí"),
    (":shower:", "shower, tắm, bath, vòi hoa sen, vòi sen"),
    (":bathtub:", "bathtub, tắm, bath, bồn tắm"),
    (":key:", "key, chìa khóa, mật khẩu, truy cập, password, lock and key, keys"),
    (":old_key:", "old key, chìa khóa, lock and key, key, keys"),
    (":couch_and_lamp:", "couch and lamp, phòng khách, living room, couch, sofa"),
    (":sleeping_accommodation:", "sleeping accommodation, giường, phòng ngủ, nghỉ ngơi, bed, bedroom, chăn ấm nệm êm, buồn ngủ, sleep, sleeping, sleepy, zzz, ngủ, khò, ngủ sớm, ngủ muộn, đi ngủ"),
    (":bed:", "bed, 419, giường, phòng ngủ, nghỉ ngơi, bedroom, giường đơn gối chiếc, khách sạn tình yêu, love hotel, tình một đêm, khách sạn, hotel, nhà nghỉ"),
    (":door:", "door, cửa"),
    (":bellhop_bell:", "bellhop bell, chuông, bell"),
    (":frame_with_picture:", "frame with picture, tranh vẽ, picture"),
    (":world_map:", "world map, bản đồ, map, thế gian, thế giới"),
    (":umbrella_on_ground:", "umbrella on ground, cây dù, ô dù, bãi biển, tắm biển, đi biển, ra biển, dạo biển, phượt, travel, đưa nhau đi trốn, đi chơi, dã ngoại, picnic, du lịch"),
    (":moyai:", "moyai, đảo phục sinh, christmas island, moai"),
    (":shopping_bags:", "shopping bags, mua sắm, shopping, túi giấy, túi hàng"),
    (":balloon:", "balloon, bóng bay, lễ hội, party, bóng, banh, bong bóng"),
    (":flags:", "flags, năm mới, new year, mùa xuân, spring, xuân sang, đèn cá chép, carp streamer"),
    (":ribbon:", "ribbon, chiếc nơ, trang trí, bow, nơ, ruy băng"),
    (":gift:", "gift, hộp quà, tặng quà, sinh nhật, wrapped gift, present, noel, giáng sinh, noen, christmas, xmas, quà, thưởng"),
    (":confetti_ball:", "confetti ball, quả cầu pháo hoa, lễ hội, celebrate, bung lụa, xõa, bê xê lết, năm mới, new year, mùa xuân, spring, xuân sang, chúc mừng, ăn mừng, tưng bừng, hoành tráng, mở tiệc, party, pạc ty, rửa thôi, tiệc mừng, tiệc tùng, bánh sinh nhật, birthday cake, chúc mừng sinh nhật, happy birthday, hpbd"),
    (":tada:", "tada, pháo giấy, chúc mừng, ăn mừng, party, congrats, bung lụa, xõa, bê xê lết, năm mới, new year, mùa xuân, spring, xuân sang, confetti ball, tưng bừng, hoành tráng, mở tiệc, pạc ty, rửa thôi, tiệc mừng, tiệc tùng, bánh sinh nhật, birthday cake, chúc mừng sinh nhật, happy birthday, hpbd"),
    (":dolls:", "dolls, búp bê nhật, japanese dolls"),
    (":wind_chime:", "wind chime, chuông gió"),
    (":crossed_flags:", "crossed flags, lá cờ, flag, cờ chéo, ngoại giao"),
    (":izakaya_lantern:", "izakaya lantern, lồng đèn"),
    (":email:", "email, phong bì, envelope, bì thư, phong thư, lá thư"),
    (":envelope_with_arrow:", "envelope with arrow, thư đến, hộp thư, envelope arrow, inbox, incoming envelope, thư về, có thư, incoming mail, incoming letter"),
    (":incoming_envelope:", "incoming envelope, gửi thư, tin nhắn đến, thư đến, thư về, có thư, incoming mail, incoming letter"),
    (":e-mail:", "e mail, thư điện tử, email, mail"),
    (":love_letter:", "love letter, thư tình"),
    (":postbox:", "postbox, thùng thư, bưu chính, hộp thư"),
    (":mailbox_closed:", "mailbox closed, thùng thư, postbox, bưu chính, hộp thư"),
    (":mailbox:", "mailbox, thùng thư, postbox, bưu chính, hộp thư"),
    (":mailbox_with_mail:", "mailbox with mail, thùng thư, postbox, bưu chính, hộp thư"),
    (":mailbox_with_no_mail:", "mailbox with no mail, thùng thư, postbox, bưu chính, hộp thư"),
    (":package:", "package, hàng hoá, gói hàng"),
    (":postal_horn:", "postal horn, nhiều chuyện, talkative, buôn dưa lê, tám chuyện, bà tám, tù và"),
    (":inbox_tray:", "inbox tray, nhập hàng, download, tải về, tải xuống"),
    (":outbox_tray:", "outbox tray, xuất hàng, upload"),
    (":scroll:", "scroll, cuộn giấy"),
    (":page_with_curl:", "page with curl, văn bản, hợp đồng, giấy tờ, page curl, document, cuộn giấy, scroll"),
    (":bookmark_tabs:", "bookmark tabs, đánh dấu trang, tài liệu, sổ đánh dấu"),
    (":bar_chart:", "bar chart, biểu đồ cột, thống kê, báo cáo, analytics, xu hướng, trend, biểu đồ, chart, report"),
    (":chart_with_upwards_trend:", "chart with upwards trend, tăng trưởng, biểu đồ đi lên, chart increasing, growth, biểu đồ đường, line chart, line graph, xu hướng, trend, biểu đồ, chart, báo cáo, report, tăng, upward trend"),
    (":chart_with_downwards_trend:", "chart with downwards trend, giảm sút, biểu đồ đi xuống, chart decreasing, biểu đồ đường, line chart, line graph, xu hướng, trend, biểu đồ, chart, báo cáo, report, giảm, downward trend"),
    (":page_facing_up:", "page facing up, tài liệu, trang giấy, file, page, document, tờ giấy, giấy tờ, giấy A4, giấy in"),
    (":date:", "date, lịch, ngày tháng, hẹn, calendar, schedule"),
    (":calendar:", "calendar, lịch xé, kế hoạch, tear off calendar, lịch, lịch lốc, tear-off calendar"),
    (":spiral_calendar_pad:", "spiral calendar pad, lịch, calendar, lịch lốc, tear-off calendar"),
    (":card_index:", "card index, thẻ đánh dấu, bộ phiếu"),
    (":card_file_box:", "card file box, hộp hồ sơ"),
    (":ballot_box_with_ballot:", "ballot box with ballot, bầu cử, bỏ phiếu, đi bầu, thùng phiếu, bốc thăm"),
    (":file_cabinet:", "file cabinet, tủ hồ sơ, hộp hồ sơ, card file box"),
    (":clipboard:", "clipboard, phiếu ghi chú"),
    (":spiral_note_pad:", "spiral note pad, phiếu ghi chú, clipboard, ghi chú, memo, notes, cuốn tập, notebook, sổ tay, nhật kí, tập vở"),
    (":file_folder:", "file folder, thư mục, tập tin"),
    (":open_file_folder:", "open file folder, mở thư mục, hồ sơ"),
    (":card_index_dividers:", "card index dividers, phân loại hồ sơ, thẻ, thẻ đánh dấu"),
    (":rolled_up_newspaper:", "rolled up newspaper, báo chí, newspaper, báo mới, tờ báo, đọc báo, tin nóng"),
    (":newspaper:", "newspaper, báo chí, báo mới, tờ báo, đọc báo, tin nóng"),
    (":notebook:", "notebook, cuốn tập, sổ tay, nhật kí, tập vở"),
    (":closed_book:", "closed book, sách, gấp sách, đề đóng, book"),
    (":green_book:", "green book, sách xanh lá"),
    (":blue_book:", "blue book, sách xanh"),
    (":orange_book:", "orange book, sách cam"),
    (":notebook_with_decorative_cover:", "notebook with decorative cover, cuốn tập, notebook, sổ tay, nhật kí, tập vở"),
    (":ledger:", "ledger, sổ cái"),
    (":books:", "books, sách, học tập, thư viện, study, read, chồng sách, kho sách"),
    (":book:", "book, sách mở, đọc sách, tài liệu, open book, reading, mở sách, đề mở"),
    (":link:", "link, liên kết, đường dẫn, kết nối, url, chain, hyperlink, sợi xích, xích lại"),
    (":paperclip:", "paperclip, kẹp giấy, đính kèm tệp, attach"),
    (":linked_paperclips:", "linked paperclips, kẹp giấy, paperclip"),
    (":scissors:", "scissors, cái kéo, cắt, cut, tiệm hớt tóc, barber pole, barber shop, tiệm cắt tóc, kéo"),
    (":triangular_ruler:", "triangular ruler, ê ke, kỹ thuật, hình học, thước tam giác"),
    (":straight_ruler:", "straight ruler, thước kẻ, đo đạc"),
    (":pushpin:", "pushpin, ghim, đính ghim, quan trọng, pin, kim đính"),
    (":round_pushpin:", "round pushpin, vị trí, địa điểm, ghim bản đồ, location, kim đính, pushpin, kim đầu tròn"),
    (":triangular_flag_on_post:", "triangular flag on post, lá cờ, flag, cờ tam giác, triangular flag"),
    (":waving_white_flag:", "waving white flag, lá cờ, flag, cờ trắng, white flag"),
    (":waving_black_flag:", "waving black flag, lá cờ, flag, cờ đen, black flag"),
    (":closed_lock_with_key:", "closed lock with key, chìa khóa, lock and key, key, keys"),
    (":lock:", "lock, ổ khóa, bảo mật, riêng tư, ẩn, locked, privacy, security, khoá, padlock, ổ khoá, bí mật, secret, tuyệt mật"),
    (":unlock:", "unlock, mở khoá, open lock, ổ khoá mở"),
    (":lock_with_ink_pen:", "lock with ink pen, kí đảm bảo, kí bảo mật, security, signature"),
    (":lower_left_ballpoint_pen:", "lower left ballpoint pen, bút, pen, bút bi, ballpoint pen"),
    (":lower_left_fountain_pen:", "lower left fountain pen, bút, pen, ngòi bút, nib, ngòi viết, bút mực, fountain pen"),
    (":black_nib:", "black nib, bút, pen, ngòi bút, nib, ngòi viết, bút mực, fountain pen"),
    (":memo:", "memo, ghi chú, viết bài, biên bản, note, edit, notes"),
    (":pencil2:", "pencil2, bút, pen, bút chì, pencil, viết chì"),
    (":lower_left_crayon:", "lower left crayon, bút, pen, bút sáp, sáp màu, crayon, màu sáp"),
    (":lower_left_paintbrush:", "lower left paintbrush, bút, pen, bút lông, bút vẽ, paintbrush"),
    (":mag:", "mag, kính lúp, tìm kiếm, tra cứu, magnifying glass, search, phóng to, soi"),
    (":mag_right:", "mag right, kính lúp, magnifying glass, phóng to, soi"),
    (":heart:", "heart, trái tim, tim đỏ, yêu, thích, tim, red heart, love, tim anh, tim em, con tim, trong tim"),
    (":yellow_heart:", "yellow heart, trái tim vàng, tình bạn, tim, friendship, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":green_heart:", "green heart, trái tim xanh lá, hy vọng, tim, nature, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":blue_heart:", "blue heart, trái tim xanh dương, tin tưởng, tim, trust, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":purple_heart:", "purple heart, trái tim tím, thủy chung, tim, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":broken_heart:", "broken heart, tan vỡ, trái tim tan vỡ, thất tình, heartbreak, chia tay, break up, không thuộc về nhau, tan nát, vỡ tim, đau lòng, đau trong tim, đau trong lòng, dằm trong tim, trái tim, heart, tim anh, tim em, con tim, trong tim, đau khổ, anguished, suffering, đau đớn, đớn đau"),
    (":heavy_heart_exclamation_mark_ornament:", "heavy heart exclamation mark ornament, dấu chấm than trái tim, yêu, heart exclamation, trái tim, heart, tim anh, tim em, con tim, trong tim, love, iu, iêu, tình yêu, tình iu, tình iêu, tình cảm, tình củm, ngôn tình"),
    (":two_hearts:", "two hearts, hai trái tim, tình yêu, đôi tim, love, duyên phận, heart arrow, trái tim, heart, tim anh, tim em, con tim, trong tim, yêu, iu, iêu, tình iu, tình iêu, tình cảm, tình củm, ngôn tình"),
    (":revolving_hearts:", "revolving hearts, trái tim xoay, rung động, vòng tròn tình yêu, revoling hearts, say tình, sóng tình, bắn tim"),
    (":heartbeat:", "heartbeat, tim đập, hồi hộp, yêu, beating heart, rung động, sparkling heart, rộn ràng, thình thịch, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":heartpulse:", "heartpulse, trái tim lớn dần, hạnh phúc, growing heart, ruy băng, ribbon, rung động, sparkling heart, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":sparkling_heart:", "sparkling heart, trái tim lấp lánh, rực rỡ, rung động, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":cupid:", "cupid, mũi tên xuyên tim, trúng tiếng sét, heart arrow, rung động, sparkling heart, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":gift_heart:", "gift heart, hộp quà trái tim, tặng quà, heart ribbon, gift, ngọt, sweet, quà tặng tình yêu, ribbon heart, valentine, lễ tình nhân, lễ tình yêu, kỉ niệm, trái tim, heart, tim anh, tim em, con tim, trong tim, quà, thưởng"),
    (":heart_decoration:", "heart decoration, biểu tượng trái tim, cảm ơn, cám ơn, thank, thanks, thank you, tks, đa tạ, hoạ tiết trái tim, trái tim, heart, tim anh, tim em, con tim, trong tim"),
    (":peace_symbol:", "peace symbol, hình xăm, tha thu, tattoo, đi xăm, hòa bình, peace"),
    (":latin_cross:", "latin cross, hình xăm, tha thu, tattoo, đi xăm, kitô, cơ đốc giáo, christian, thánh giá, công giáo rôma"),
    (":star_and_crescent:", "star and crescent, hình xăm, tha thu, tattoo, đi xăm, hồi giáo, muslin, đạo hồi"),
    (":om_symbol:", "om symbol, hình xăm, tha thu, tattoo, đi xăm, aumkara, omkara, pranava, hindu, hinduism"),
    (":wheel_of_dharma:", "wheel of dharma, hình xăm, tha thu, tattoo, đi xăm, buddhist, dharma"),
    (":star_of_david:", "star of david, hình xăm, tha thu, tattoo, đi xăm, do thái, judaism, sao david"),
    (":six_pointed_star:", "six pointed star, ngôi sao, star, sao 5 cánh, sao mai, sao sáu cánh, sao 6 cánh, solomon star"),
    (":menorah_with_nine_branches:", "menorah with nine branches, do thái, judaism, lễ hội ánh sáng, menorah, candelabrum, hanukkah, chanukiah, lạy, cúng, vái"),
    (":yin_yang:", "yin yang, hình xăm, tha thu, tattoo, đi xăm, âm dương, lưỡng cực"),
    (":orthodox_cross:", "orthodox cross, hình xăm, tha thu, tattoo, đi xăm, kitô, cơ đốc giáo, christian, công giáo phương đông"),
    (":place_of_worship:", "place of worship, nhà thờ, church, cầu nguyện, pray, nguyện cầu, cầu xin, làm ơn, năn nỉ, please, plz, lạy, cúng, vái"),
    (":ophiuchus:", "ophiuchus, xà phu, pophiuchus"),
    (":aries:", "aries, bạch dương"),
    (":taurus:", "taurus, kim ngưu"),
    (":gemini:", "gemini, song tử"),
    (":cancer:", "cancer, cự giải"),
    (":leo:", "leo, sư tử"),
    (":virgo:", "virgo, xử nữ"),
    (":libra:", "libra, cán cân, scales, công lý, công bằng, bình đẳng, thiên bình"),
    (":scorpius:", "scorpius, bọ cạp, scorpio, thần nông"),
    (":sagittarius:", "sagittarius, nhân mã"),
    (":capricorn:", "capricorn, ma kết, capriconus"),
    (":aquarius:", "aquarius, bảo bình"),
    (":pisces:", "pisces, song ngư"),
    (":id:", "id, identification, chứng mình thư, nhận dạng"),
    (":atom_symbol:", "atom symbol, nguyên tử, atom"),
    (":u7a7a:", "u7a7a, empty and available"),
    (":u5272:", "u5272, phép chia, division, divide, toán chia, sale"),
    (":radioactive_sign:", "radioactive sign, phóng xạ, radioactive, hạt nhân"),
    (":biohazard_sign:", "biohazard sign, vũ khí sinh học, biohazard, t-virus"),
    (":mobile_phone_off:", "mobile phone off, tắt điện thoại"),
    (":vibration_mode:", "vibration mode, chế độ rung"),
    (":u6709:", "u6709, own, possess"),
    (":u7121:", "u7121, lack, none"),
    (":u7533:", "u7533, request, application form"),
    (":u55b6:", "u55b6, open for bussiness, operating"),
    (":u6708:", "u6708, trăng, moon, ông trăng, chị hằng, ông giăng, trăng tròn, full moon, trăng rằm, nguyệt lão"),
    (":eight_pointed_black_star:", "eight pointed black star, ngôi sao, star, sao 5 cánh, sao mai, sao tám cánh, eight point star, orange star, sao 8 cánh"),
    (":vs:", "vs, đối đầu, solo, so sánh, đọ sức, so tài"),
    (":accept:", "accept, đồng ý, chấp nhận"),
    (":white_flower:", "white flower, số một, hạng nhất, số dzách, giỏi, xứng đáng, hạng 1, vĩ đại, vinh quang, thành tích, huy hoàng, hoàn hảo, chuẩn từng, tuyệt vời, tuyệt dzời, tuyệt zời, tiệt zời, xuất xắc, xinh, đẹp, hoa trắng, hoa bé ngoan"),
    (":ideograph_advantage:", "ideograph advantage, good bargain"),
    (":secret:", "secret, bí mật, tuyệt mật"),
    (":congratulations:", "congratulations, pray for happiness"),
    (":u5408:", "u5408, đồng ý, accept, chấp nhận"),
    (":u6e80:", "u6e80, full"),
    (":u7981:", "u7981, cấm, prohibit, restrict, forbid, cấm kị, biển cấm"),
    (":a:", "a, máu a, a button"),
    (":b:", "b, máu b, b button"),
    (":ab:", "ab, máu ab, ab button"),
    (":cl:", "cl, clear, xóa"),
    (":o2:", "o2, máu o, o button"),
    (":sos:", "sos, cấp cứu, cứu hộ, cứu nạn, nguy cấp"),
    (":no_entry:", "no entry, cấm, prohibit, restrict, forbid, cấm kị, biển cấm, cấm vào, no enter"),
    (":name_badge:", "name badge, thẻ tên"),
    (":no_entry_sign:", "no entry sign, cấm, prohibit, restrict, forbid, cấm kị, biển cấm, cấm vào, no entry, no enter"),
    (":x:", "x, sai, hủy, từ chối, dấu nhân, cross mark, no, cancel, dấu chéo, cross, đáp án sai, wrong, sai rồi, không được, không đâu, không hề, không có cửa, không dám đâu, never, không bao giờ, không bao vờ, ne vờ"),
    (":o:", "o, vòng tròn, circle, hình tròn, đáp án đúng, correct, đúng rồi, đúng đó, hợp lý, hợp lí, chịu"),
    (":anger:", "anger, mặt trời, sun, nắng, rực rỡ, nóng, nực, giận, rage, tức wa, đừng giỡn, đừng đùa, dám chơi, đừng nhờn, không chơi nữa, bỏ nha, cái quái gì thế, cái quần gì thế, tức, angry, hận, hựn, gay gắt, cái vẹo gì thế"),
    (":hotsprings:", "hotsprings, suối nước nóng, hot springs"),
    (":no_pedestrians:", "no pedestrians, cấm đi bộ, cấm qua đường"),
    (":do_not_litter:", "do not litter, không xả rác"),
    (":no_bicycles:", "no bicycles, cấm xe đạp, no bicycle"),
    (":non-potable_water:", "non potable water, không uống được, non-potable water, không được uống, cúp nước"),
    (":underage:", "underage, 18+, no one under eighteen, người lớn, kiểm duyệt, mười tám, adult only"),
    (":no_mobile_phones:", "no mobile phones, cấm dùng điện thoại, no mobile phone"),
    (":exclamation:", "exclamation, chấm than, quan trọng, khẩn, important, dấu chấm than, exclamation mark"),
    (":grey_exclamation:", "grey exclamation, dấu chấm than, exclamation mark, chấm than"),
    (":question:", "question, dấu hỏi, thắc mắc, hỏi, question mark, chấm hỏi, tại sao, why"),
    (":grey_question:", "grey question, dấu hỏi, question mark, chấm hỏi, tại sao, why"),
    (":bangbang:", "bangbang, dấu chấm than, exclamation mark, chấm than"),
    (":interrobang:", "interrobang, chấm than chấm hỏi, exclammation question mark"),
    (":100:", "100, một trăm điểm, hoàn hảo, chuẩn, hundred, perfect, chuẩn từng, tuyệt vời, tuyệt dzời, tuyệt zời, tiệt zời, xuất xắc, xinh, đẹp, hundred points, điểm tối đa, điểm tuyệt đối"),
    (":low_brightness:", "low brightness, độ sáng mờ, nắng nhẹ, chống chói, giảm độ sáng"),
    (":high_brightness:", "high brightness, độ sáng cao, nắng to, nắng cực, mặt trời, sun, nắng, rực rỡ, nóng, nực"),
    (":trident:", "trident, đinh ba, trident emblem"),
    (":fleur_de_lis:", "fleur de lis, hình xăm, tha thu, tattoo, đi xăm, phù điêu, fleur-de-lis, new orleans saints, scouts"),
    (":part_alternation_mark:", "part alternation mark"),
    (":warning:", "warning, cảnh báo, chú ý, nguy hiểm, alert, cẩn thận"),
    (":children_crossing:", "children crossing, trẻ em qua đường"),
    (":beginner:", "beginner, bắt đầu, begin, start, khởi đầu"),
    (":recycle:", "recycle, tái sử dụng, recycling, tái chế"),
    (":u6307:", "u6307, ngón tay, finger"),
    (":chart:", "chart, tài chính, finance, thị trường, market, tiền tệ"),
    (":sparkle:", "sparkle, lấp lánh, lung linh, sáng chói, shining, glowing"),
    (":eight_spoked_asterisk:", "eight spoked asterisk, ngôi sao, star, sao 5 cánh, sao mai, sao tám cánh, eight point star, orange star, sao 8 cánh"),
    (":eject:", "eject, lấy đĩa, lấy dĩa, nhả đĩa, nhả dĩa, thay đĩa, thay dĩa"),
    (":negative_squared_cross_mark:", "negative squared cross mark, dấu chéo, cross, đáp án sai, wrong, sai rồi, không được, không đâu, không hề, không có cửa, không dám đâu, never, không bao giờ, không bao vờ, ne vờ"),
    (":white_check_mark:", "white check mark, hoàn thành, đúng, duyệt, tích xanh, check mark, done, ok, chọn, radio button, đánh dấu, tick"),
    (":diamond_shape_with_a_dot_inside:", "diamond shape with a dot inside"),
    (":cyclone:", "cyclone, gió lốc, lốc xoáy, gió giật, giông tố, lốc, tornado, chém gió, trảm phong, wind, gió, bão, cyclope, hurricane, spiral, swirl"),
    (":loop:", "loop, hai vòng tròn, double curly loop, voicemail"),
    (":globe_with_meridians:", "globe with meridians, bản đồ, map, thế gian, thế giới, hòa bình, peace, địa cầu, globe with merdians, quốc tế, earth, planet, hành tinh, www, world wide web, trái đất"),
    (":m:", "m, tàu điện ngầm, metro"),
    (":atm:", "atm, automated teller machine, rút tiền"),
    (":sa:", "sa, sale, miễn phí, free, khuyến mãi, khuyến mại, on the house"),
    (":passport_control:", "passport control, kiểm tra hộ chiếu, cơ quan di trú"),
    (":customs:", "customs, kiểm tra hành lý, kiểm tra hành lí, hải quan"),
    (":baggage_claim:", "baggage claim, chỗ nhận hành lý, băng chuyền nhận hành lí, nơi nhận hành lí"),
    (":left_luggage:", "left luggage, hành lí kí gửi, hành lí thất lạc, hành lý thất lạc"),
    (":wheelchair:", "wheelchair, xe lăn, người khuyết tật, bệnh nhân"),
    (":no_smoking:", "no smoking, không hút thuốc, cấm hút thuốc"),
    (":wc:", "wc, đi vệ sinh, mắc ị, mắc ỉa, đại tiện, tiểu tiện, water closet, toalet, toa let, toilet, bồn cầu, bệ xí"),
    (":parking:", "parking, bãi đậu xe, parking lot, bãi đỗ xe, bãi giữ xe"),
    (":potable_water:", "potable water, nước uống, nước sạch, vòi nước"),
    (":mens:", "mens, phòng vệ sinh nam, men's room, nhà vệ sinh nam, toalet nam"),
    (":womens:", "womens, phòng vệ sinh nữ, women's room, nhà vệ sinh nữ, toalet nữ"),
    (":baby_symbol:", "baby symbol, em bé, baby, trẻ em, trẻ sơ sinh, con nít, trẻ con"),
    (":restroom:", "restroom, đi vệ sinh, mắc ị, mắc ỉa, đại tiện, tiểu tiện, phòng vệ sinh, nhà vệ sinh"),
    (":put_litter_in_its_place:", "put litter in its place, thùng rác, littering, xả rác, bỏ rác, dọn dẹp"),
    (":cinema:", "cinema, rạp phim, chiếu phim, chiếu bóng"),
    (":signal_strength:", "signal strength, cột sóng, antenna bar, cột ăng ten, vạch sóng, sóng điện thoại, sóng mạnh"),
    (":koko:", "koko, đích đến, squared katakana koko, here, điểm đến, destination"),
    (":ng:", "ng, no good, blooper"),
    (":ok:", "ok, đồng ý, accept, chấp nhận, oke, okie, ô kê, sẵn sàng"),
    (":up:", "up, lên cấp, level up"),
    (":cool:", "cool, kool, bảnh, ngầu, kul, cá tính, phong cách, quen với điều đó đi, nổi tiếng, nổi bật"),
    (":new:", "new, mới mẻ, mới tinh, mới về, như mới"),
    (":free:", "free, miễn phí, khuyến mãi, khuyến mại, on the house"),
    (":zero:", "zero, số 0, phím 0"),
    (":one:", "one, số 1, phím 1"),
    (":two:", "two, số 2, phím 2"),
    (":three:", "three, số 3, phím 3"),
    (":four:", "four, số 4, phím 4"),
    (":five:", "five, số 5, phím 5"),
    (":six:", "six, số 6, phím 6"),
    (":seven:", "seven, số 7, phím 7"),
    (":eight:", "eight, số 8, phím 8"),
    (":nine:", "nine, số 9, phím 9"),
    (":keycap_ten:", "keycap ten"),
    (":keycap_star:", "keycap star, phím sao, *"),
    (":1234:", "1234, chữ số, numbers"),
    (":arrow_forward:", "arrow forward, rẽ phải, quẹo phải, bên phải, tay phải, phát nhạc, play button, chơi nhạc, nút play"),
    (":double_vertical_bar:", "double vertical bar, tạm dừng, pause, tạm ngưng"),
    (":black_right_pointing_triangle_with_double_vertical_bar:", "black right pointing triangle with double vertical bar, play or pause"),
    (":black_square_for_stop:", "black square for stop, dừng nhạc, ngưng nhạc, stop, ngừng chơi, dừng chơi, dừng phát, ngừng phát, ngưng phát, ngưng chơi"),
    (":black_circle_for_record:", "black circle for record, thu âm, record"),
    (":black_right_pointing_double_triangle_with_vertical_bar:", "black right pointing double triangle with vertical bar, bài tiếp theo, next track, bài sau"),
    (":black_left_pointing_double_triangle_with_vertical_bar:", "black left pointing double triangle with vertical bar, bài trước, last track, previous track"),
    (":fast_forward:", "fast forward, tua nhanh"),
    (":rewind:", "rewind, nút tua lại, fast reverse button, trả băng, tua lại, tua ngược, trở lại, quay lại, back, trở về"),
    (":twisted_rightwards_arrows:", "twisted rightwards arrows, trộn bài hát, shuffle"),
    (":repeat:", "repeat, vòng lặp, loop, lặp, tuần hoàn, reapeat, refresh, làm mới, f5"),
    (":repeat_one:", "repeat one, lặp một lần, loop once, trước sau như một, repeat single"),
    (":arrow_backward:", "arrow backward, chạy lùi, reverse button, nút tua lại, fast reverse button, trả băng, tua lại, tua ngược, trở lại, quay lại, back, trở về, bên trái, left pointing, rẽ trái, tay trái"),
    (":arrow_up_small:", "arrow up small, nút lên, up button, đi lên, hướng bắc, north, đi thẳng, phương bắc, trên cùng, top arrow, top, phía trên, lên, up pointing, trên"),
    (":arrow_down_small:", "arrow down small, nút xuống, down button, đi xuống, xuống, down pointing, dưới, đằng sau"),
    (":arrow_double_up:", "arrow double up, thăng hoa, fast up, bay hơi, up nhanh, trên cùng, top arrow, top, phía trên, lên, up pointing, trên"),
    (":arrow_double_down:", "arrow double down, rơi, fast down, tải nhanh, nhập hàng, inbox tray, download, tải về, tải xuống, xuống, down pointing, dưới, đằng sau"),
    (":arrow_right:", "arrow right, rẽ phải, quẹo phải, bên phải, tay phải, hướng đông, east, phương đông"),
    (":arrow_left:", "arrow left, hướng tây, west, left, phương tây, trở lại, quay lại, back, trở về, bên trái, left pointing, rẽ trái, tay trái"),
    (":arrow_up:", "arrow up, hướng bắc, north, đi thẳng, phương bắc, trên cùng, top arrow, top, phía trên, lên, up pointing, trên"),
    (":arrow_down:", "arrow down, hướng nam, down arrow, south, phương nam, xuống, down pointing, dưới, đằng sau"),
    (":arrow_upper_right:", "arrow upper right, trên bên trái, north east, đông bắc, up right"),
    (":arrow_lower_right:", "arrow lower right, dưới bên phải, south east, đông nam, down right"),
    (":arrow_lower_left:", "arrow lower left, dưới bên trái, south west, tây nam, down left"),
    (":arrow_upper_left:", "arrow upper left, trên bên phải, north west, tây bắc, up left"),
    (":arrow_up_down:", "arrow up down, lên xuống, up down"),
    (":left_right_arrow:", "left right arrow, mũi tên trái phải, trái phải"),
    (":arrows_counterclockwise:", "arrows counterclockwise, ngược chiều kim đồng hồ, anticlockwise, nghịch chiều"),
    (":arrow_right_hook:", "arrow right hook, vòng qua phải, left arrow curving right"),
    (":leftwards_arrow_with_hook:", "leftwards arrow with hook, vòng qua trái, right arrow curving left"),
    (":arrow_heading_up:", "arrow heading up, lên, up pointing, trên"),
    (":arrow_heading_down:", "arrow heading down, xuống, down pointing, dưới, đằng sau"),
    (":hash:", "hash, phím thăng, #"),
    (":information_source:", "information source, thông tin, information"),
    (":abc:", "abc, chữ latin, latin letters"),
    (":abcd:", "abcd, chữ latin, latin letters, chữ thường, latin lowercase, viết thường"),
    (":capital_abcd:", "capital abcd, chữ latin, latin letters, chữ hoa, latin uppercase, viết hoa"),
    (":symbols:", "symbols, kí hiệu"),
    (":musical_note:", "musical note, nốt nhạc, âm nhạc, music, ca nhạc"),
    (":notes:", "notes, giai điệu, nghe nhạc, hát, music, song, âm nhạc, ca nhạc, nhiều nốt nhạc, multiple musical notes, nhịp điệu, beat"),
    (":wavy_dash:", "wavy dash, sóng, wave"),
    (":curly_loop:", "curly loop, vòng tròn, circle, hình tròn, ruy băng, ribbon"),
    (":heavy_check_mark:", "heavy check mark, chọn, radio button, đánh dấu, check mark, tick"),
    (":arrows_clockwise:", "arrows clockwise, chiều kim đồng hồ, clockwise"),
    (":heavy_plus_sign:", "heavy plus sign, phép cộng, plus, toán cộng, chữ thập"),
    (":heavy_minus_sign:", "heavy minus sign, phép trừ, minus, toán trừ, gạch ngang"),
    (":heavy_division_sign:", "heavy division sign, phép chia, division, divide, toán chia"),
    (":heavy_multiplication_x:", "heavy multiplication x, phép nhân, multiplication, toán nhân, dấu chéo, cross"),
    (":heavy_dollar_sign:", "heavy dollar sign, mê tiền, ham giàu, money-mouth, làm giàu không khó, nhà có điều kiện, thực dụng, tiền, money"),
    (":currency_exchange:", "currency exchange, tài chính, finance, thị trường, market, tiền tệ, đổi tiền, tỉ giá, forex, ngoại tệ"),
    (":copyright:", "copyright, bản quyền"),
    (":registered:", "registered, registerded, được đăng kí, đã đăng kí"),
    (":tm:", "tm, trademark, thương hiệu"),
    (":end:", "end, kết thúc"),
    (":back:", "back, trở lại, quay lại, trở về"),
    (":on:", "on"),
    (":top:", "top, trên cùng, top arrow, phía trên"),
    (":soon:", "soon, sớm thôi, nhanh thôi, sắp rồi, sắp tới rồi"),
    (":ballot_box_with_check:", "ballot box with check, chọn, radio button, trắc nghiệm, khảo sát, checked, đánh dấu, check mark, tick"),
    (":radio_button:", "radio button, chọn"),
    (":white_circle:", "white circle, chấm tròn, dot"),
    (":black_circle:", "black circle, chấm tròn, dot"),
    (":red_circle:", "red circle, vòng tròn, circle, hình tròn"),
    (":large_blue_circle:", "large blue circle, vòng tròn, circle, hình tròn"),
    (":small_orange_diamond:", "small orange diamond, hình thoi"),
    (":small_blue_diamond:", "small blue diamond, hình thoi"),
    (":large_orange_diamond:", "large orange diamond, hình thoi"),
    (":large_blue_diamond:", "large blue diamond, hình thoi"),
    (":small_red_triangle:", "small red triangle, nút lên, up button, đi lên, hướng bắc, north, đi thẳng, phương bắc, lên, up pointing, trên"),
    (":black_small_square:", "black small square, hình vuông, square"),
    (":white_small_square:", "white small square, hình vuông, square"),
    (":black_large_square:", "black large square, hình vuông, square"),
    (":white_large_square:", "white large square, hình vuông, square"),
    (":small_red_triangle_down:", "small red triangle down, nút xuống, down button, đi xuống, xuống, down pointing, dưới, đằng sau"),
    (":black_medium_square:", "black medium square, hình vuông, square"),
    (":white_medium_square:", "white medium square, hình vuông, square"),
    (":black_medium_small_square:", "black medium small square, hình vuông, square"),
    (":white_medium_small_square:", "white medium small square, hình vuông, square"),
    (":black_square_button:", "black square button, hình vuông, square"),
    (":white_square_button:", "white square button, hình vuông, square"),
    (":speaker:", "speaker, bật loa, speaker on, âm lượng nhỏ, giảm âm lượng, reduce volume, decrease volume, mở nhỏ lại, loa, âm lượng"),
    (":sound:", "sound, loa, speaker, âm lượng"),
    (":loud_sound:", "loud sound, bật to, spearker loud, âm lượng to, tăng âm lượng, increase volume, mở to lên, loa, speaker, âm lượng"),
    (":mute:", "mute, tắt tiếng, speaker off, silent mode, mute volume, chế độ rung, vibration mode"),
    (":mega:", "mega, nhiều chuyện, talkative, buôn dưa lê, tám chuyện, bà tám, loa phóng thanh, megaphone"),
    (":loudspeaker:", "loudspeaker, nhiều chuyện, talkative, buôn dưa lê, tám chuyện, bà tám, loa điện"),
    (":bell:", "bell, chuông, thông báo, nhắc nhở, notification"),
    (":no_bell:", "no bell, tắt chuông, im lặng, bell slash, mute"),
    (":black_joker:", "black joker, đánh bài, playing cards, poker, cờ bạc, gambling, casino, đánh bạc, hên xui, ngẫu nhiên, phăng teo, joker"),
    (":mahjong:", "mahjong, đánh bài, playing cards, poker, cờ bạc, gambling, casino, đánh bạc, hên xui, ngẫu nhiên, mạt chược"),
    (":spades:", "spades, bích, spade suit"),
    (":clubs:", "clubs, nhép, club suit, tép, chuồn"),
    (":hearts:", "hearts, cơ, heart suit"),
    (":diamonds:", "diamonds, rô, diamond suit"),
    (":flower_playing_cards:", "flower playing cards, đánh bài, playing cards, poker, cờ bạc, gambling, casino, đánh bạc, hên xui, ngẫu nhiên, bài hoa, flower playing card"),
    (":thought_balloon:", "thought balloon, suy nghĩ, mơ mộng, ý nghĩ, mơ ước"),
    (":right_anger_bubble:", "right anger bubble, chửi thề, chửi lộn, cãi lộn"),
    (":speech_balloon:", "speech balloon, bong bóng chat, tin nhắn, nói, chat, nhắn tin, pm, chat riêng, trò chuyện, nói chuyện, chatting, nói lên, diễn thuyết, diễn giả, hội thảo"),
    (":left_speech_bubble:", "left speech bubble, nhắn tin, pm, chat riêng, trò chuyện, speech balloon, nói chuyện, chat, chatting, nói lên, diễn thuyết, diễn giả, hội thảo"),
    (":clock1:", "clock1, 1 giờ, one o'clock, một giờ, 1:00, 1h"),
    (":clock2:", "clock2, 2 giờ, two o'clock, hai giờ, 2:00, 2h"),
    (":clock3:", "clock3, 3 giờ, three o'clock, ba giờ, 3:00, 3h"),
    (":clock4:", "clock4, 4 giờ, four o'clock, bốn giờ, 4:00, 4h"),
    (":clock5:", "clock5, 5 giờ, five o'clock, năm giờ, 5:00, 5h"),
    (":clock6:", "clock6, 6 giờ, six o'clock, sáu giờ, 6:00, 6h"),
    (":clock7:", "clock7, 7 giờ, seven o'clock, bảy giờ, 7:00, 7h"),
    (":clock8:", "clock8, 8 giờ, eight o'clock, tám giờ, 8:00, 8h"),
    (":clock9:", "clock9, 9 giờ, nine o'clock, chín giờ, 9:00, 9h"),
    (":clock10:", "clock10, 10 giờ, ten o'clock, mười giờ, 10:00, 10h"),
    (":clock11:", "clock11, 11 giờ, eleven o'clock, mười một giờ, 11:00, 11h"),
    (":clock12:", "clock12, 12 giờ, twelve o'clock, mười hai giờ, 12:00, 12h"),
    (":clock130:", "clock130, 1 giờ rưỡi, one thirty, một giờ rưỡi, 1:30, 1h30"),
    (":clock230:", "clock230, 2 giờ rưỡi, two thirty, hai giờ rưỡi, 2:30, 2h30"),
    (":clock330:", "clock330, 3 giờ rưỡi, three thirty, ba giờ rưỡi, 3:30, 3h30"),
    (":clock430:", "clock430, 4 giờ rưỡi, four thirty, bốn giờ rưỡi, 4:30, 4h30"),
    (":clock530:", "clock530, 5 giờ rưỡi, five thirty, năm giờ rưỡi, 5:30, 5h30"),
    (":clock630:", "clock630, 6 giờ rưỡi, six thirty, sáu giờ rưỡi, 6:30, 6h30"),
    (":clock730:", "clock730, 7 giờ rưỡi, seven thirty, bảy giờ rưỡi, 7:30, 7h30"),
    (":clock830:", "clock830, 8 giờ rưỡi, eight thirty, tám giờ rưỡi, 8:30, 8h30"),
    (":clock930:", "clock930, 9 giờ rưỡi, nine thirty, chín giờ rưỡi, 9:30, 9h30"),
    (":clock1030:", "clock1030, 10 giờ rưỡi, ten thirty, mười giờ rưỡi, 10:30, 10h30"),
    (":clock1130:", "clock1130, 11 giờ rưỡi, eleven thirty, mười một giờ rưỡi, 11:30, 11h30"),
    (":clock1230:", "clock1230, 12 giờ rưỡi, twelve thirty o'clock, mười hai giờ rưỡi, 12:30, 12h30"),
    (":flag-ac:", "flag ac, flag, cờ, quốc kỳ, ac, ascension"),
    (":flag-ad:", "flag ad, flag, cờ, quốc kỳ, ad, andorra"),
    (":flag-ae:", "flag ae, flag, cờ, quốc kỳ, ae, united arab emirates"),
    (":flag-af:", "flag af, flag, cờ, quốc kỳ, af, afghanistan"),
    (":flag-ag:", "flag ag, flag, cờ, quốc kỳ, ag, antigua & barbuda"),
    (":flag-ai:", "flag ai, flag, cờ, quốc kỳ, ai, anguilla"),
    (":flag-al:", "flag al, flag, cờ, quốc kỳ, al, albania"),
    (":flag-am:", "flag am, flag, cờ, quốc kỳ, am, armenia"),
    (":flag-ao:", "flag ao, flag, cờ, quốc kỳ, ao, angola"),
    (":flag-aq:", "flag aq, flag, cờ, quốc kỳ, aq, antarctica, nam cực"),
    (":flag-ar:", "flag ar, argentina, flag, cờ, quốc kỳ, ar"),
    (":flag-as:", "flag as, flag, cờ, quốc kỳ, as, American Samoa"),
    (":flag-at:", "flag at, flag, cờ, quốc kỳ, at, austria, nước áo"),
    (":flag-au:", "flag au, úc, australia, flag, cờ, quốc kỳ, au"),
    (":flag-aw:", "flag aw, flag, cờ, quốc kỳ, aw, aruba"),
    (":flag-ax:", "flag ax, flag, cờ, quốc kỳ, ax, Åland islands"),
    (":flag-az:", "flag az, flag, cờ, quốc kỳ, az, azerbaijan"),
    (":flag-ba:", "flag ba, flag, cờ, quốc kỳ, ba, bosnia & herzegovina"),
    (":flag-bb:", "flag bb, flag, cờ, quốc kỳ, bb, barbados"),
    (":flag-bd:", "flag bd, flag, cờ, quốc kỳ, bd, bangladesh"),
    (":flag-be:", "flag be, flag, cờ, quốc kỳ, be, belgium"),
    (":flag-bf:", "flag bf, flag, cờ, quốc kỳ, bf, burkina faso"),
    (":flag-bg:", "flag bg, flag, cờ, quốc kỳ, bg, bulgaria"),
    (":flag-bh:", "flag bh, flag, cờ, quốc kỳ, bh, bahrain"),
    (":flag-bi:", "flag bi, flag, cờ, quốc kỳ, bi, burundi"),
    (":flag-bj:", "flag bj, flag, cờ, quốc kỳ, bj, benin"),
    (":flag-bl:", "flag bl, saint barthelemy, flag, cờ, quốc kỳ, bl"),
    (":flag-bm:", "flag bm, flag, cờ, quốc kỳ, bm, bermuda"),
    (":flag-bn:", "flag bn, flag, cờ, quốc kỳ, bn, brunei"),
    (":flag-bo:", "flag bo, flag, cờ, quốc kỳ, bo, bolivia"),
    (":flag-bq:", "flag bq, caribbean netherlands, flag, cờ, quốc kỳ, bq"),
    (":flag-br:", "flag br, brazil, flag, cờ, quốc kỳ, br"),
    (":flag-bs:", "flag bs, flag, cờ, quốc kỳ, bs, bahamas"),
    (":flag-bt:", "flag bt, flag, cờ, quốc kỳ, bt, bhutan"),
    (":flag-bv:", "flag bv, flag, cờ, quốc kỳ, bv, bouvet island"),
    (":flag-bw:", "flag bw, flag, cờ, quốc kỳ, bw, botswana"),
    (":flag-by:", "flag by, flag, cờ, quốc kỳ, by, belarus"),
    (":flag-bz:", "flag bz, flag, cờ, quốc kỳ, bz, belize"),
    (":flag-ca:", "flag ca, canada, flag, cờ, quốc kỳ, ca"),
    (":flag-cc:", "flag cc, flag, cờ, quốc kỳ, cc, cocos islands, keeling"),
    (":flag-cd:", "flag cd, flag, cờ, quốc kỳ, cd, congo kinshasa"),
    (":flag-cf:", "flag cf, flag, cờ, quốc kỳ, cf, central african republic"),
    (":flag-cg:", "flag cg, flag, cờ, quốc kỳ, cg, congo brazzaville"),
    (":flag-ch:", "flag ch, flag, cờ, quốc kỳ, ch, switzerland, thụy sỹ"),
    (":flag-ci:", "flag ci, flag, cờ, quốc kỳ, ci, côte d’ivoire"),
    (":flag-ck:", "flag ck, flag, cờ, quốc kỳ, ck, cook islands"),
    (":flag-cl:", "flag cl, flag, cờ, quốc kỳ, cl, chile"),
    (":flag-cm:", "flag cm, flag, cờ, quốc kỳ, cm, cameroon"),
    (":flag-cn:", "flag cn, trung quốc, tàu, china, flag, cờ, quốc kỳ, cn, bắc kinh"),
    (":flag-co:", "flag co, flag, cờ, quốc kỳ, co, colombia"),
    (":flag-cp:", "flag cp, flag, cờ, quốc kỳ, cp, clipperton island"),
    (":flag-cr:", "flag cr, flag, cờ, quốc kỳ, cr, costa rica"),
    (":flag-cu:", "flag cu, flag, cờ, quốc kỳ, cu, cuba"),
    (":flag-cv:", "flag cv, flag, cờ, quốc kỳ, cv, cape verde"),
    (":flag-cw:", "flag cw, flag, cờ, quốc kỳ, cw, curaçao"),
    (":flag-cx:", "flag cx, flag, cờ, quốc kỳ, cx, đảo phục sinh, christmas island"),
    (":flag-cy:", "flag cy, flag, cờ, quốc kỳ, cy, cyprus"),
    (":flag-cz:", "flag cz, flag, cờ, quốc kỳ, cz, cộng hòa séc, czech republic"),
    (":flag-de:", "flag de, đức, germany, flag, cờ, quốc kỳ, de"),
    (":flag-dg:", "flag dg, diego garcia, flag, cờ, quốc kỳ, dg"),
    (":flag-dj:", "flag dj, flag, cờ, quốc kỳ, dj, djibouti"),
    (":flag-dk:", "flag dk, flag, cờ, quốc kỳ, dk, đan mạch, denmark"),
    (":flag-dm:", "flag dm, flag, cờ, quốc kỳ, dm, dominica"),
    (":flag-do:", "flag do, flag, cờ, quốc kỳ, do, cộng hòa dominica, dominican republic"),
    (":flag-dz:", "flag dz, flag, cờ, quốc kỳ, dz, algeria"),
    (":flag-ea:", "flag ea, ceuta melilla, flag, cờ, quốc kỳ, ea"),
    (":flag-ec:", "flag ec, flag, cờ, quốc kỳ, ec, ecuador"),
    (":flag-ee:", "flag ee, flag, cờ, quốc kỳ, ee, estonia"),
    (":flag-eg:", "flag eg, flag, cờ, quốc kỳ, eg, ai cập, egypt"),
    (":flag-eh:", "flag eh, western sahara, flag, cờ, quốc kỳ, eh"),
    (":flag-er:", "flag er, flag, cờ, quốc kỳ, er, eritrea"),
    (":flag-es:", "flag es, tây ban nha, spain, flag, cờ, quốc kỳ, es, tậy ban nha"),
    (":flag-et:", "flag et, flag, cờ, quốc kỳ, et, ethiopia"),
    (":flag-eu:", "flag eu, flag, cờ, quốc kỳ, eu, liên minh châu âu, european union"),
    (":flag-fi:", "flag fi, flag, cờ, quốc kỳ, fi, phần lan, finland"),
    (":flag-fj:", "flag fj, flag, cờ, quốc kỳ, fj, fiji"),
    (":flag-fk:", "flag fk, falkland islands, flag, cờ, quốc kỳ, fk"),
    (":flag-fm:", "flag fm, flag, cờ, quốc kỳ, fm, micronesia"),
    (":flag-fo:", "flag fo, flag, cờ, quốc kỳ, fo, faroe islands"),
    (":flag-fr:", "flag fr, pháp, france, flag, cờ, quốc kỳ, fr, nước pháp, cờ pháp, ở pháp, bên pháp, xuất xứ pháp, hàng pháp"),
    (":flag-ga:", "flag ga, flag, cờ, quốc kỳ, ga, gabon"),
    (":flag-gb:", "flag gb, anh, vương quốc anh, united kingdom, uk, britain, flag, cờ, quốc kỳ, gb, liên hiệp anh"),
    (":flag-gd:", "flag gd, flag, cờ, quốc kỳ, gd, grenada"),
    (":flag-ge:", "flag ge, flag, cờ, quốc kỳ, ge, georgia"),
    (":flag-gf:", "flag gf, french guiana, flag, cờ, quốc kỳ, gf"),
    (":flag-gg:", "flag gg, flag, cờ, quốc kỳ, gg, guernsey"),
    (":flag-gh:", "flag gh, flag, cờ, quốc kỳ, gh, ghana"),
    (":flag-gi:", "flag gi, flag, cờ, quốc kỳ, gi, gibraltar"),
    (":flag-gl:", "flag gl, flag, cờ, quốc kỳ, gl, greenland"),
    (":flag-gm:", "flag gm, flag, cờ, quốc kỳ, gm, gambia"),
    (":flag-gn:", "flag gn, flag, cờ, quốc kỳ, gn, guinea"),
    (":flag-gp:", "flag gp, guadeloupe, flag, cờ, quốc kỳ, gp"),
    (":flag-gq:", "flag gq, flag, cờ, quốc kỳ, gq, equatorial guinea"),
    (":flag-gr:", "flag gr, flag, cờ, quốc kỳ, gr, hy lạp, greece"),
    (":flag-gs:", "flag gs, south georgia, flag, cờ, quốc kỳ, gs"),
    (":flag-gt:", "flag gt, flag, cờ, quốc kỳ, gt, guatemala"),
    (":flag-gu:", "flag gu, flag, cờ, quốc kỳ, gu, guam"),
    (":flag-gw:", "flag gw, flag, cờ, quốc kỳ, gw, guinea-bissau"),
    (":flag-gy:", "flag gy, flag, cờ, quốc kỳ, gy, guyana"),
    (":flag-hk:", "flag hk, flag, cờ, quốc kỳ, hk, hồng kông, hong kong"),
    (":flag-hm:", "flag hm, flag, cờ, quốc kỳ, hm, Heard & McDonald Islands"),
    (":flag-hn:", "flag hn, flag, cờ, quốc kỳ, hn, honduras"),
    (":flag-hr:", "flag hr, flag, cờ, quốc kỳ, hr, croatia"),
    (":flag-ht:", "flag ht, flag, cờ, quốc kỳ, ht, haiti"),
    (":flag-hu:", "flag hu, flag, cờ, quốc kỳ, hu, hungary"),
    (":flag-ic:", "flag ic, flag, cờ, quốc kỳ, ic, canary islands"),
    (":flag-id:", "flag id, indonesia, flag, cờ, quốc kỳ, id"),
    (":flag-ie:", "flag ie, flag, cờ, quốc kỳ, ie, ireland, ai len"),
    (":flag-il:", "flag il, flag, cờ, quốc kỳ, il, israel"),
    (":flag-im:", "flag im, flag, cờ, quốc kỳ, im, isle of man"),
    (":flag-in:", "flag in, ấn độ, india, flag, cờ, quốc kỳ, in"),
    (":flag-io:", "flag io, flag, cờ, quốc kỳ, io, british indian ocean territory"),
    (":flag-iq:", "flag iq, flag, cờ, quốc kỳ, iq, iraq"),
    (":flag-ir:", "flag ir, flag, cờ, quốc kỳ, ir, iran"),
    (":flag-is:", "flag is, flag, cờ, quốc kỳ, is, iceland, ai xơ len"),
    (":flag-it:", "flag it, ý, italy, flag, cờ, quốc kỳ, it, nước ý"),
    (":flag-je:", "flag je, flag, cờ, quốc kỳ, je, jersey"),
    (":flag-jm:", "flag jm, flag, cờ, quốc kỳ, jm, jamaica"),
    (":flag-jo:", "flag jo, flag, cờ, quốc kỳ, jo, jordan"),
    (":flag-jp:", "flag jp, nhật bản, nhật, japan, flag, cờ, quốc kỳ, jp, map of japan, phù tang, nước nhật, bên nhật, ở nhật, xuất xứ nhật, hàng nhật"),
    (":flag-ke:", "flag ke, flag, cờ, quốc kỳ, ke, kenya"),
    (":flag-kg:", "flag kg, flag, cờ, quốc kỳ, kg, kyrgyzstan"),
    (":flag-kh:", "flag kh, campuchia, cambodia, flag, cờ, quốc kỳ, kh"),
    (":flag-ki:", "flag ki, flag, cờ, quốc kỳ, ki, kiribati"),
    (":flag-km:", "flag km, flag, cờ, quốc kỳ, km, comoros"),
    (":flag-kn:", "flag kn, flag, cờ, quốc kỳ, kn, saint kitts & nevis"),
    (":flag-kp:", "flag kp, flag, cờ, quốc kỳ, kp, north korea, bắc triều tiên"),
    (":flag-kr:", "flag kr, hàn quốc, hàn, south korea, korea, flag, cờ, quốc kỳ, kr, nam triều tiên"),
    (":flag-kw:", "flag kw, flag, cờ, quốc kỳ, kw, kuwait, cô oét"),
    (":flag-ky:", "flag ky, flag, cờ, quốc kỳ, ky, cayman islands"),
    (":flag-kz:", "flag kz, flag, cờ, quốc kỳ, kz, kazakhstan"),
    (":flag-la:", "flag la, lào, laos, flag, cờ, quốc kỳ, la"),
    (":flag-lb:", "flag lb, flag, cờ, quốc kỳ, lb, lebanon"),
    (":flag-lc:", "flag lc, flag, cờ, quốc kỳ, lc, saint lucia"),
    (":flag-li:", "flag li, flag, cờ, quốc kỳ, li, liechtenstein"),
    (":flag-lk:", "flag lk, flag, cờ, quốc kỳ, lk, sri lanka"),
    (":flag-lr:", "flag lr, flag, cờ, quốc kỳ, lr, liberia"),
    (":flag-ls:", "flag ls, flag, cờ, quốc kỳ, ls, lesotho"),
    (":flag-lt:", "flag lt, flag, cờ, quốc kỳ, lt, lithuania"),
    (":flag-lu:", "flag lu, flag, cờ, quốc kỳ, lu, luxembourg"),
    (":flag-lv:", "flag lv, flag, cờ, quốc kỳ, lv, latvia"),
    (":flag-ly:", "flag ly, flag, cờ, quốc kỳ, ly, libya"),
    (":flag-ma:", "flag ma, flag, cờ, quốc kỳ, ma, morocco"),
    (":flag-mc:", "flag mc, flag, cờ, quốc kỳ, mc, monaco"),
    (":flag-md:", "flag md, flag, cờ, quốc kỳ, md, moldova"),
    (":flag-me:", "flag me, flag, cờ, quốc kỳ, me, montenegro"),
    (":flag-mf:", "flag mf, saint martin, flag, cờ, quốc kỳ, mf"),
    (":flag-mg:", "flag mg, flag, cờ, quốc kỳ, mg, madagascar"),
    (":flag-mh:", "flag mh, flag, cờ, quốc kỳ, mh, marshall islands"),
    (":flag-mk:", "flag mk, flag, cờ, quốc kỳ, mk, macedonia"),
    (":flag-ml:", "flag ml, flag, cờ, quốc kỳ, ml, mali"),
    (":flag-mm:", "flag mm, flag, cờ, quốc kỳ, mm, myanmar, miến điện"),
    (":flag-mn:", "flag mn, flag, cờ, quốc kỳ, mn, mongolia, mông cổ"),
    (":flag-mo:", "flag mo, flag, cờ, quốc kỳ, mo, macau, ma cao"),
    (":flag-mp:", "flag mp, flag, cờ, quốc kỳ, mp, northern mariana islands"),
    (":flag-mq:", "flag mq, martinique, flag, cờ, quốc kỳ, mq"),
    (":flag-mr:", "flag mr, flag, cờ, quốc kỳ, mr, mauritania"),
    (":flag-ms:", "flag ms, flag, cờ, quốc kỳ, ms, montserrat"),
    (":flag-mt:", "flag mt, flag, cờ, quốc kỳ, mt, malta"),
    (":flag-mu:", "flag mu, flag, cờ, quốc kỳ, mu, mauritius"),
    (":flag-mv:", "flag mv, flag, cờ, quốc kỳ, mv, maldives"),
    (":flag-mw:", "flag mw, flag, cờ, quốc kỳ, mw, malawi"),
    (":flag-mx:", "flag mx, flag, cờ, quốc kỳ, mx, mexico"),
    (":flag-my:", "flag my, malaysia, flag, cờ, quốc kỳ, my"),
    (":flag-mz:", "flag mz, flag, cờ, quốc kỳ, mz, mozambique"),
    (":flag-na:", "flag na, flag, cờ, quốc kỳ, na, namibia"),
    (":flag-nc:", "flag nc, new caledonia, flag, cờ, quốc kỳ, nc"),
    (":flag-ne:", "flag ne, flag, cờ, quốc kỳ, ne, niger"),
    (":flag-nf:", "flag nf, flag, cờ, quốc kỳ, nf, norfolk island"),
    (":flag-ng:", "flag ng, flag, cờ, quốc kỳ, ng, nigeria"),
    (":flag-ni:", "flag ni, flag, cờ, quốc kỳ, ni, nicaragua"),
    (":flag-nl:", "flag nl, flag, cờ, quốc kỳ, nl, netherlands, hà lan"),
    (":flag-no:", "flag no, flag, cờ, quốc kỳ, no, norway, na uy"),
    (":flag-np:", "flag np, flag, cờ, quốc kỳ, np, nepal"),
    (":flag-nr:", "flag nr, flag, cờ, quốc kỳ, nr, nauru"),
    (":flag-nu:", "flag nu, flag, cờ, quốc kỳ, nu, niue"),
    (":flag-nz:", "flag nz, flag, cờ, quốc kỳ, nz, new zealand"),
    (":flag-om:", "flag om, flag, cờ, quốc kỳ, om, oman"),
    (":flag-pa:", "flag pa, flag, cờ, quốc kỳ, pa, panama"),
    (":flag-pe:", "flag pe, flag, cờ, quốc kỳ, pe, peru"),
    (":flag-pf:", "flag pf, flag, cờ, quốc kỳ, pf, french polynesia"),
    (":flag-pg:", "flag pg, flag, cờ, quốc kỳ, pg, papua new guinea"),
    (":flag-ph:", "flag ph, philippines, flag, cờ, quốc kỳ, ph"),
    (":flag-pk:", "flag pk, flag, cờ, quốc kỳ, pk, pakistan"),
    (":flag-pl:", "flag pl, flag, cờ, quốc kỳ, pl, poland, ba lan"),
    (":flag-pm:", "flag pm, saint pierre miquelon, flag, cờ, quốc kỳ, pm"),
    (":flag-pn:", "flag pn, flag, cờ, quốc kỳ, pn, pitcairn islands"),
    (":flag-pr:", "flag pr, flag, cờ, quốc kỳ, pr, puerto rico"),
    (":flag-ps:", "flag ps, flag, cờ, quốc kỳ, ps, palestinian territories"),
    (":flag-pt:", "flag pt, bồ đào nha, portugal, flag, cờ, quốc kỳ, pt"),
    (":flag-pw:", "flag pw, flag, cờ, quốc kỳ, pw, palau"),
    (":flag-py:", "flag py, flag, cờ, quốc kỳ, py, paraguay"),
    (":flag-qa:", "flag qa, flag, cờ, quốc kỳ, qa, qatar"),
    (":flag-re:", "flag re, reunion, flag, cờ, quốc kỳ, re"),
    (":flag-ro:", "flag ro, flag, cờ, quốc kỳ, ro, romania"),
    (":flag-rs:", "flag rs, flag, cờ, quốc kỳ, rs, serbia"),
    (":flag-ru:", "flag ru, nga, russia, flag, cờ, quốc kỳ, ru, liên bang nga"),
    (":flag-rw:", "flag rw, flag, cờ, quốc kỳ, rw, rwanda"),
    (":flag-sa:", "flag sa, flag, cờ, quốc kỳ, sa, saudi arabia"),
    (":flag-sb:", "flag sb, flag, cờ, quốc kỳ, sb, solomon islands"),
    (":flag-sc:", "flag sc, flag, cờ, quốc kỳ, sc, seychelles"),
    (":flag-sd:", "flag sd, flag, cờ, quốc kỳ, sd, sudan"),
    (":flag-se:", "flag se, flag, cờ, quốc kỳ, se, sweden, thụy điển"),
    (":flag-sg:", "flag sg, singapore, flag, cờ, quốc kỳ, sg"),
    (":flag-sh:", "flag sh, flag, cờ, quốc kỳ, sh, saint helena"),
    (":flag-si:", "flag si, flag, cờ, quốc kỳ, si, slovenia"),
    (":flag-sj:", "flag sj, flag, cờ, quốc kỳ, sj, svalbard & jan mayen"),
    (":flag-sk:", "flag sk, flag, cờ, quốc kỳ, sk, slovakia"),
    (":flag-sl:", "flag sl, flag, cờ, quốc kỳ, sl, sierra leone"),
    (":flag-sm:", "flag sm, flag, cờ, quốc kỳ, sm, san marino"),
    (":flag-sn:", "flag sn, flag, cờ, quốc kỳ, sn, senegal"),
    (":flag-so:", "flag so, flag, cờ, quốc kỳ, so, somalia"),
    (":flag-sr:", "flag sr, flag, cờ, quốc kỳ, sr, suriname"),
    (":flag-ss:", "flag ss, flag, cờ, quốc kỳ, ss, south sudan"),
    (":flag-st:", "flag st, flag, cờ, quốc kỳ, st, são tomé & príncipe"),
    (":flag-sv:", "flag sv, flag, cờ, quốc kỳ, sv, el salvador"),
    (":flag-sx:", "flag sx, flag, cờ, quốc kỳ, sx, sint maarten"),
    (":flag-sy:", "flag sy, flag, cờ, quốc kỳ, sy, syria"),
    (":flag-sz:", "flag sz, flag, cờ, quốc kỳ, sz, swaziland"),
    (":flag-ta:", "flag ta, flag, cờ, quốc kỳ, ta, tristan da cunha"),
    (":flag-tc:", "flag tc, flag, cờ, quốc kỳ, tc, turks & caicos islands"),
    (":flag-td:", "flag td, flag, cờ, quốc kỳ, td, chad"),
    (":flag-tf:", "flag tf, french southern territories, flag, cờ, quốc kỳ, tf"),
    (":flag-tg:", "flag tg, flag, cờ, quốc kỳ, tg, togo"),
    (":flag-th:", "flag th, thái lan, thailand, flag, cờ, quốc kỳ, th"),
    (":flag-tj:", "flag tj, flag, cờ, quốc kỳ, tj, tajikistan"),
    (":flag-tk:", "flag tk, flag, cờ, quốc kỳ, tk, tokelau"),
    (":flag-tl:", "flag tl, flag, cờ, quốc kỳ, tl, timor-leste"),
    (":flag-tm:", "flag tm, flag, cờ, quốc kỳ, tm, turkmenistan"),
    (":flag-tn:", "flag tn, flag, cờ, quốc kỳ, tn, tunisia"),
    (":flag-to:", "flag to, flag, cờ, quốc kỳ, to, tonga"),
    (":flag-tr:", "flag tr, flag, cờ, quốc kỳ, tr, thổ nhĩ kỳ, gà tây, turkey"),
    (":flag-tt:", "flag tt, flag, cờ, quốc kỳ, tt, trinidad & tobago"),
    (":flag-tv:", "flag tv, flag, cờ, quốc kỳ, tv, tuvalu"),
    (":flag-tw:", "flag tw, đài loan, taiwan, flag, cờ, quốc kỳ, tw"),
    (":flag-tz:", "flag tz, tanzania, flag, cờ, quốc kỳ, tz"),
    (":flag-ua:", "flag ua, ukraine, flag, cờ, quốc kỳ, ua"),
    (":flag-ug:", "flag ug, uganda, flag, cờ, quốc kỳ, ug"),
    (":flag-um:", "flag um, united states minor outlying islands, flag, cờ, quốc kỳ, um"),
    (":flag-us:", "flag us, mỹ, hoa kỳ, united states, usa, america, flag, cờ, quốc kỳ, us, nước mỹ, cờ mỹ, bên mỹ, ở mỹ, xuất xứ mỹ, ở mẽo, bên mẽo, hàng mỹ, hàng mẽo"),
    (":flag-uy:", "flag uy, flag, cờ, quốc kỳ, uy, uruguay"),
    (":flag-uz:", "flag uz, flag, cờ, quốc kỳ, uz, uzbekistan"),
    (":flag-va:", "flag va, flag, cờ, quốc kỳ, va, vatican city"),
    (":flag-vc:", "flag vc, flag, cờ, quốc kỳ, vc, saint vincent & grenadines, saint vincent and the grenadines"),
    (":flag-ve:", "flag ve, flag, cờ, quốc kỳ, ve, venezuela"),
    (":flag-vg:", "flag vg, flag, cờ, quốc kỳ, vg, british virgin islands"),
    (":flag-vi:", "flag vi, flag, cờ, quốc kỳ, vi, virgin islands"),
    (":flag-vn:", "flag vn, việt nam, viet nam, vietnam, cờ đỏ sao vàng, flag, cờ, quốc kỳ, vn"),
    (":flag-vu:", "flag vu, flag, cờ, quốc kỳ, vu, vanuatu"),
    (":flag-wf:", "flag wf, wallis futuna, flag, cờ, quốc kỳ, wf"),
    (":flag-ws:", "flag ws, flag, cờ, quốc kỳ, ws, samoa"),
    (":flag-xk:", "flag xk, kosovo, flag, cờ, quốc kỳ, xk"),
    (":flag-ye:", "flag ye, flag, cờ, quốc kỳ, ye, yemen"),
    (":flag-yt:", "flag yt, mayotte, flag, cờ, quốc kỳ, yt"),
    (":flag-za:", "flag za, flag, cờ, quốc kỳ, za, south africa, nam phi"),
    (":flag-zm:", "flag zm, flag, cờ, quốc kỳ, zm, zambia"),
    (":flag-zw:", "flag zw, flag, cờ, quốc kỳ, zw, zimbabwe"),
];

type LookupValue = (u8, u8, &'static str, bool);

fn lookup_map() -> &'static HashMap<Cow<'static, str>, LookupValue> {
    static MAP: OnceLock<HashMap<Cow<'static, str>, LookupValue>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map = HashMap::with_capacity(ZALO_PICKER_ITEMS.len() * 2 + 32);
        for item in ZALO_PICKER_ITEMS {
            let val = (item.col, item.row, item.wire, item.is_zalo_custom);
            map.insert(Cow::Borrowed(item.key), val);
            if !item.is_zalo_custom {
                map.entry(Cow::Borrowed(item.wire)).or_insert(val);
                if (item.wire.contains('\u{200D}') || item.wire.ends_with('\u{20E3}'))
                    && item.wire.contains('\u{FE0F}')
                {
                    let stripped: String =
                        item.wire.chars().filter(|&c| c != '\u{FE0F}').collect();
                    map.entry(Cow::Owned(stripped)).or_insert(val);
                }
            }
        }
        for &(key, col, row) in ZALO_HIDDEN_EMOTICONS {
            map.entry(Cow::Borrowed(key)).or_insert((col, row, key, true));
        }
        map
    })
}

struct AsciiEmoticonTrie {
    nodes: Vec<AsciiTrieNode>,
}

struct AsciiTrieNode {
    next: [u16; 96],
    value: Option<(u8, u8)>,
}

impl AsciiTrieNode {
    fn new() -> Self {
        Self {
            next: [0; 96],
            value: None,
        }
    }
}

impl AsciiEmoticonTrie {
    fn build() -> Self {
        let mut nodes = vec![AsciiTrieNode::new()];
        let mut insert = |pattern: &str, col: u8, row: u8| {
            let mut cur = 0usize;
            for b in pattern.bytes() {
                let lb = b.to_ascii_lowercase();
                if !(0x20..=0x7F).contains(&lb) {
                    return;
                }
                let idx = (lb - 0x20) as usize;
                let mut next_id = nodes[cur].next[idx];
                if next_id == 0 {
                    next_id = nodes.len() as u16;
                    nodes.push(AsciiTrieNode::new());
                    nodes[cur].next[idx] = next_id;
                }
                cur = next_id as usize;
            }
            nodes[cur].value = Some((col, row));
        };

        for item in ZALO_PICKER_ITEMS {
            if item.is_zalo_custom {
                insert(item.key, item.col, item.row);
            }
        }
        for &(key, col, row) in ZALO_HIDDEN_EMOTICONS {
            insert(key, col, row);
        }

        Self { nodes }
    }

    #[inline]
    fn step(&self, node: usize, lower_ascii: u8) -> u16 {
        if !(0x20..=0x7F).contains(&lower_ascii) {
            return 0;
        }
        self.nodes[node].next[(lower_ascii - 0x20) as usize]
    }
}

fn ascii_trie() -> &'static AsciiEmoticonTrie {
    static TRIE: OnceLock<AsciiEmoticonTrie> = OnceLock::new();
    TRIE.get_or_init(AsciiEmoticonTrie::build)
}

pub fn zalo_emoji_uv(col: u8, row: u8) -> egui::Rect {
    let sheet_w = (ZALO_EMOJI_SHEET_COLS * ZALO_EMOJI_CELL_PX) as f32;
    let sheet_h = (ZALO_EMOJI_SHEET_ROWS * ZALO_EMOJI_CELL_PX) as f32;
    let cell = ZALO_EMOJI_CELL_PX as f32;
    let c = col.clamp(1, ZALO_EMOJI_SHEET_COLS as u8) as f32 - 1.0;
    let r = row.clamp(1, ZALO_EMOJI_SHEET_ROWS as u8) as f32 - 1.0;
    let half_u = 0.5 / sheet_w;
    let half_v = 0.5 / sheet_h;
    let u0 = (c * cell) / sheet_w + half_u;
    let u1 = ((c + 1.0) * cell) / sheet_w - half_u;
    let v0 = (r * cell) / sheet_h + half_v;
    let v1 = ((r + 1.0) * cell) / sheet_h - half_v;
    egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1))
}

pub fn lookup_zalo_emoji(token: &str) -> Option<(u8, u8, &'static str, bool)> {
    if token.is_empty() || token.ends_with('\u{FE0E}') {
        return None;
    }
    let map = lookup_map();
    if let Some(&hit) = map.get(token) {
        return Some(hit);
    }
    if token.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = token.to_ascii_lowercase();
        if let Some(&hit) = map.get(lower.as_str()) {
            return Some(hit);
        }
    }
    if token.contains('\u{FE0F}') {
        let stripped: String = token.chars().filter(|&c| c != '\u{FE0F}').collect();
        if !stripped.is_empty()
            && let Some(&hit) = map.get(stripped.as_str())
        {
            return Some(hit);
        }
    }
    None
}

#[inline]
fn is_regional_indicator(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

#[inline]
fn is_skin_tone(c: char) -> bool {
    ('\u{1F3FB}'..='\u{1F3FF}').contains(&c)
}

#[inline]
fn is_tag_char(c: char) -> bool {
    ('\u{E0020}'..='\u{E007E}').contains(&c)
}

#[inline]
fn is_bmp_emoji_presentation(c: char) -> bool {
    matches!(
        c as u32,
        0x231A..=0x231B
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
    )
}

#[inline]
fn is_bmp_emoji_base(c: char) -> bool {
    matches!(
        c as u32,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x231A..=0x231B
            | 0x2328
            | 0x23CF
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x2604
            | 0x260E
            | 0x2611
            | 0x2614..=0x2615
            | 0x2618
            | 0x261D
            | 0x2620
            | 0x2622..=0x2623
            | 0x2626
            | 0x262A
            | 0x262E..=0x262F
            | 0x2638..=0x263A
            | 0x2640
            | 0x2642
            | 0x2648..=0x2653
            | 0x265F..=0x2660
            | 0x2663
            | 0x2665..=0x2666
            | 0x2668
            | 0x267B
            | 0x267E..=0x267F
            | 0x2692..=0x2697
            | 0x2699
            | 0x269B..=0x269C
            | 0x26A0..=0x26A1
            | 0x26A7
            | 0x26AA..=0x26AB
            | 0x26B0..=0x26B1
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26C8
            | 0x26CE..=0x26CF
            | 0x26D1
            | 0x26D3..=0x26D4
            | 0x26E9..=0x26EA
            | 0x26F0..=0x26F5
            | 0x26F7..=0x26FA
            | 0x26FD
            | 0x2702
            | 0x2705
            | 0x2708..=0x270D
            | 0x270F
            | 0x2712
            | 0x2714
            | 0x2716
            | 0x271D
            | 0x2721
            | 0x2728
            | 0x2733..=0x2734
            | 0x2744
            | 0x2747
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2763..=0x2764
            | 0x2795..=0x2797
            | 0x27A1
            | 0x27B0
            | 0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
    )
}

#[inline]
fn is_astral_emoji_base(c: char) -> bool {
    matches!(
        c as u32,
        0x1F004
            | 0x1F0CF
            | 0x1F170..=0x1F171
            | 0x1F17E..=0x1F17F
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F201..=0x1F202
            | 0x1F21A
            | 0x1F22F
            | 0x1F232..=0x1F23A
            | 0x1F250..=0x1F251
            | 0x1F300..=0x1F3FA
            | 0x1F400..=0x1F64F
            | 0x1F680..=0x1F6FF
            | 0x1F7E0..=0x1F7EB
            | 0x1F7F0
            | 0x1F900..=0x1FAFF
    )
}

#[inline]
fn is_emoji_component_base(c: char) -> bool {
    is_astral_emoji_base(c) || is_bmp_emoji_base(c)
}

fn try_match_keycap(text: &str, start: usize) -> Option<usize> {
    let rest = &text[start..];
    let mut chars = rest.chars();
    let first = chars.next()?;
    if !matches!(first, '0'..='9' | '*' | '#') {
        return None;
    }
    match chars.next()? {
        '\u{20E3}' => Some(start + first.len_utf8() + '\u{20E3}'.len_utf8()),
        '\u{FE0F}' => match chars.next()? {
            '\u{20E3}' => {
                Some(start + first.len_utf8() + '\u{FE0F}'.len_utf8() + '\u{20E3}'.len_utf8())
            }
            _ => None,
        },
        _ => None,
    }
}

fn consume_emoji_atom(text: &str, start: usize) -> Option<(usize, bool)> {
    let rest = &text[start..];
    let base = rest.chars().next()?;
    if !is_emoji_component_base(base) {
        return None;
    }
    let mut cur = start + base.len_utf8();
    let mut suppressed = false;

    while let Some(next_ch) = text[cur..].chars().next() {
        if next_ch == '\u{FE0E}' {
            cur += next_ch.len_utf8();
            suppressed = true;
            break;
        }
        if next_ch == '\u{FE0F}' || is_skin_tone(next_ch) {
            cur += next_ch.len_utf8();
        } else {
            break;
        }
    }

    Some((cur, suppressed))
}

enum UnicodeClusterMatch {
    Emoji(usize),
    Suppressed(usize),
    None,
}

fn scan_non_ascii_emoji_cluster(text: &str, start: usize) -> UnicodeClusterMatch {
    let rest = &text[start..];
    let Some(first) = rest.chars().next() else {
        return UnicodeClusterMatch::None;
    };

    if is_regional_indicator(first) {
        let after_first = start + first.len_utf8();
        if let Some(second) = text[after_first..].chars().next()
            && is_regional_indicator(second)
        {
            return UnicodeClusterMatch::Emoji(after_first + second.len_utf8());
        }
        return UnicodeClusterMatch::None;
    }

    if first == '\u{1F3F4}' {
        let mut cur = start + first.len_utf8();
        let mut saw_tag = false;
        while let Some(ch) = text[cur..].chars().next() {
            if is_tag_char(ch) {
                saw_tag = true;
                cur += ch.len_utf8();
            } else {
                break;
            }
        }
        if saw_tag && text[cur..].starts_with('\u{E007F}') {
            return UnicodeClusterMatch::Emoji(cur + '\u{E007F}'.len_utf8());
        }
    }

    let Some((mut cur, mut suppressed)) = consume_emoji_atom(text, start) else {
        return UnicodeClusterMatch::None;
    };

    if suppressed {
        return UnicodeClusterMatch::Suppressed(cur);
    }

    let mut has_zwj = false;
    while text[cur..].starts_with('\u{200D}') {
        let after_zwj = cur + '\u{200D}'.len_utf8();
        let Some((next_end, next_suppressed)) = consume_emoji_atom(text, after_zwj) else {
            break;
        };
        cur = next_end;
        has_zwj = true;
        if next_suppressed {
            suppressed = true;
            break;
        }
    }

    let cluster = &text[start..cur];
    if suppressed || cluster.ends_with('\u{FE0E}') {
        return UnicodeClusterMatch::Suppressed(cur);
    }

    if is_astral_emoji_base(first) {
        return UnicodeClusterMatch::Emoji(cur);
    }

    if has_zwj
        || cluster.contains('\u{FE0F}')
        || is_bmp_emoji_presentation(first)
        || lookup_zalo_emoji(cluster).is_some()
    {
        return UnicodeClusterMatch::Emoji(cur);
    }

    UnicodeClusterMatch::None
}

fn collect_ascii_candidates(
    trie: &AsciiEmoticonTrie,
    seg: &[u8],
    pos: usize,
) -> ([(usize, u8, u8); 4], usize) {
    let mut candidates = [(0usize, 0u8, 0u8); 4];
    let mut count = 0usize;
    let mut node_idx = 0usize;
    for (offset, &raw_b) in seg[pos..].iter().enumerate() {
        let next = trie.step(node_idx, raw_b.to_ascii_lowercase());
        if next == 0 {
            break;
        }
        node_idx = next as usize;
        if let Some((col, row)) = trie.nodes[node_idx].value
            && count < candidates.len()
        {
            candidates[count] = (pos + offset + 1, col, row);
            count += 1;
        }
    }
    (candidates, count)
}

fn push_partitioned_ascii_spans(seg: &str, base_offset: usize, out: &mut Vec<ZaloEmojiSpan>) {
    let bytes = seg.as_bytes();
    if bytes.is_empty() {
        return;
    }
    let trie = ascii_trie();
    let (first_cands, first_count) = collect_ascii_candidates(trie, bytes, 0);
    if first_count == 0 {
        return;
    }
    if first_count == 1 && first_cands[0].0 == bytes.len() {
        let (end_pos, col, row) = first_cands[0];
        out.push(ZaloEmojiSpan {
            start: base_offset,
            end: base_offset + end_pos,
            col_row: Some((col, row)),
            is_ascii_emoticon: true,
        });
        return;
    }

    struct Frame {
        pos: usize,
        cands: [(usize, u8, u8); 4],
        remaining: usize,
    }

    let mut failed = vec![false; bytes.len() + 1];
    let mut stack = Vec::with_capacity(8);
    stack.push(Frame {
        pos: 0,
        cands: first_cands,
        remaining: first_count,
    });

    while let Some(top) = stack.last_mut() {
        if top.remaining == 0 {
            let dead_pos = top.pos;
            failed[dead_pos] = true;
            stack.pop();
            continue;
        }
        top.remaining -= 1;
        let (end_pos, _, _) = top.cands[top.remaining];
        if end_pos == bytes.len() {
            for frame in &stack {
                let (e, col, row) = frame.cands[frame.remaining];
                out.push(ZaloEmojiSpan {
                    start: base_offset + frame.pos,
                    end: base_offset + e,
                    col_row: Some((col, row)),
                    is_ascii_emoticon: true,
                });
            }
            return;
        }
        if failed[end_pos] {
            continue;
        }
        let (next_cands, next_count) = collect_ascii_candidates(trie, bytes, end_pos);
        if next_count == 0 {
            failed[end_pos] = true;
            continue;
        }
        stack.push(Frame {
            pos: end_pos,
            cands: next_cands,
            remaining: next_count,
        });
    }
}

pub fn find_zalo_emoji_spans(text: &str, parse_ascii_emoticons: bool) -> Vec<ZaloEmojiSpan> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut ascii_seg_start: Option<usize> = Some(0);

    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            if b.is_ascii_whitespace() {
                if parse_ascii_emoticons
                    && let Some(seg_s) = ascii_seg_start
                    && seg_s < i
                {
                    push_partitioned_ascii_spans(&text[seg_s..i], seg_s, &mut spans);
                }
                i += 1;
                ascii_seg_start = Some(i);
                continue;
            }
            if matches!(b, b'0'..=b'9' | b'*' | b'#')
                && let Some(end) = try_match_keycap(text, i)
            {
                if parse_ascii_emoticons
                    && let Some(seg_s) = ascii_seg_start
                    && seg_s < i
                {
                    push_partitioned_ascii_spans(&text[seg_s..i], seg_s, &mut spans);
                }
                let col_row = lookup_zalo_emoji(&text[i..end]).map(|v| (v.0, v.1));
                spans.push(ZaloEmojiSpan {
                    start: i,
                    end,
                    col_row,
                    is_ascii_emoticon: false,
                });
                i = end;
                ascii_seg_start = Some(i);
                continue;
            }
            i += 1;
        } else {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            if ch.is_whitespace() {
                if parse_ascii_emoticons
                    && let Some(seg_s) = ascii_seg_start
                    && seg_s < i
                {
                    push_partitioned_ascii_spans(&text[seg_s..i], seg_s, &mut spans);
                }
                i += ch.len_utf8();
                ascii_seg_start = Some(i);
                continue;
            }
            match scan_non_ascii_emoji_cluster(text, i) {
                UnicodeClusterMatch::Emoji(end) => {
                    if parse_ascii_emoticons
                        && let Some(seg_s) = ascii_seg_start
                        && seg_s < i
                    {
                        push_partitioned_ascii_spans(&text[seg_s..i], seg_s, &mut spans);
                    }
                    let col_row = lookup_zalo_emoji(&text[i..end]).map(|v| (v.0, v.1));
                    spans.push(ZaloEmojiSpan {
                        start: i,
                        end,
                        col_row,
                        is_ascii_emoticon: false,
                    });
                    i = end;
                    ascii_seg_start = Some(i);
                }
                UnicodeClusterMatch::Suppressed(end) => {
                    i = end;
                    ascii_seg_start = None;
                }
                UnicodeClusterMatch::None => {
                    i += ch.len_utf8();
                    ascii_seg_start = None;
                }
            }
        }
    }

    if parse_ascii_emoticons
        && let Some(seg_s) = ascii_seg_start
        && seg_s < bytes.len()
    {
        push_partitioned_ascii_spans(&text[seg_s..], seg_s, &mut spans);
    }

    spans
}

pub fn contains_zalo_emoji_or_emoticon(text: &str, parse_ascii_emoticons: bool) -> bool {
    if text.is_empty() {
        return false;
    }
    if text.is_ascii() {
        if !parse_ascii_emoticons {
            return false;
        }
        let has_trigger = text.bytes().any(|b| {
            matches!(
                b,
                b':' | b'/'
                    | b';'
                    | b'8'
                    | b'&'
                    | b'-'
                    | b'|'
                    | b'b'
                    | b'B'
                    | b'>'
                    | b'p'
                    | b'P'
                    | b'x'
                    | b'X'
                    | b'$'
                    | b'_'
            )
        });
        if !has_trigger {
            return false;
        }
    }
    !find_zalo_emoji_spans(text, parse_ascii_emoticons).is_empty()
}

pub fn count_emoji_only_message(text: &str, parse_ascii_emoticons: bool) -> usize {
    if text.trim().is_empty() {
        return 0;
    }
    let spans = find_zalo_emoji_spans(text, parse_ascii_emoticons);
    if spans.is_empty() {
        return 0;
    }
    let mut cursor = 0usize;
    for span in &spans {
        if span.start > cursor && !text[cursor..span.start].chars().all(char::is_whitespace) {
            return 0;
        }
        cursor = span.end;
    }
    if cursor < text.len() && !text[cursor..].chars().all(char::is_whitespace) {
        return 0;
    }
    spans.len()
}

struct NormalizedSearchEntry {
    folded_keywords: String,
    folded_key: String,
    folded_cat_vi: String,
    folded_cat_en: String,
}

fn normalized_search_index() -> &'static [NormalizedSearchEntry] {
    static INDEX: OnceLock<Vec<NormalizedSearchEntry>> = OnceLock::new();
    INDEX.get_or_init(|| {
        ZALO_PICKER_ITEMS
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let raw_kw = ZALO_EMOJI_KEYWORDS.get(i).map_or("", |pair| pair.1);
                let (cat_vi, cat_en, _, _) = ZALO_EMOJI_CATEGORIES
                    .get(item.category as usize)
                    .copied()
                    .unwrap_or(("", "", 0, 0));
                NormalizedSearchEntry {
                    folded_keywords: strip_vietnamese_diacritics(raw_kw),
                    folded_key: strip_vietnamese_diacritics(item.key),
                    folded_cat_vi: strip_vietnamese_diacritics(cat_vi),
                    folded_cat_en: strip_vietnamese_diacritics(cat_en),
                }
            })
            .collect()
    })
}

pub fn search_zalo_picker_items(query: &str) -> Vec<&'static ZaloEmojiItem> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return ZALO_PICKER_ITEMS.iter().collect();
    }

    let norm_query = strip_vietnamese_diacritics(trimmed);
    let terms: Vec<&str> = norm_query.split_whitespace().collect();
    if terms.is_empty() {
        return ZALO_PICKER_ITEMS.iter().collect();
    }

    let joined_terms = terms.join(" ");
    let exact_shortcode = format!(":{joined_terms}:");
    let index = normalized_search_index();

    let mut top_tier = Vec::new();
    let mut phrase_tier = Vec::new();
    let mut exact_tier = Vec::new();
    let mut prefix_tier = Vec::new();
    let mut substring_tier = Vec::new();

    for (i, item) in ZALO_PICKER_ITEMS.iter().enumerate() {
        if item.wire == trimmed
            || item.key.eq_ignore_ascii_case(trimmed)
            || (!item.is_zalo_custom && item.wire.contains(trimmed))
        {
            top_tier.push(item);
            continue;
        }

        let entry = &index[i];
        let all_match_substring = terms.iter().all(|term| {
            entry.folded_keywords.contains(term)
                || entry.folded_key.contains(term)
                || entry.folded_cat_vi.contains(term)
                || entry.folded_cat_en.contains(term)
        });
        if !all_match_substring {
            continue;
        }

        if entry.folded_key == exact_shortcode {
            top_tier.push(item);
            continue;
        }

        let has_exact_phrase = entry
            .folded_keywords
            .split(',')
            .any(|phrase| phrase.trim() == joined_terms);
        if has_exact_phrase {
            phrase_tier.push(item);
            continue;
        }

        let kw_words = split_keyword_tokens(&entry.folded_keywords);
        let key_words = split_keyword_tokens(&entry.folded_key);
        let all_exact = terms
            .iter()
            .all(|term| kw_words.contains(term) || key_words.contains(term));
        if all_exact {
            exact_tier.push(item);
            continue;
        }

        let all_prefix = terms.iter().all(|term| {
            kw_words.iter().any(|w| w.starts_with(term))
                || key_words.iter().any(|w| w.starts_with(term))
        });
        if all_prefix {
            prefix_tier.push(item);
        } else {
            substring_tier.push(item);
        }
    }

    top_tier.extend(phrase_tier);
    top_tier.extend(exact_tier);
    top_tier.extend(prefix_tier);
    top_tier.extend(substring_tier);
    top_tier
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn official_picker_counts_and_categories_match_zalo_pc() {
        assert_eq!(ZALO_PICKER_ITEMS.len(), 1381);
        assert_eq!(ZALO_EMOJI_KEYWORDS.len(), 1381);
        assert_eq!(ZALO_EMOJI_CATEGORIES.len(), 9);
        assert_eq!(ZALO_HIDDEN_EMOTICONS.len(), 4);

        let expected_counts = [86usize, 204, 147, 67, 57, 115, 178, 270, 257];
        let mut actual_counts = [0usize; 9];
        let mut seen_keys = HashSet::new();
        for (i, item) in ZALO_PICKER_ITEMS.iter().enumerate() {
            assert!((item.category as usize) < 9);
            actual_counts[item.category as usize] += 1;
            assert!(seen_keys.insert(item.key), "duplicate key {}", item.key);
            assert_eq!(item.is_zalo_custom, item.category == 0);
            assert!((1..=ZALO_EMOJI_SHEET_COLS as u8).contains(&item.col));
            assert!((1..=ZALO_EMOJI_SHEET_ROWS as u8).contains(&item.row));
            assert_eq!(ZALO_EMOJI_KEYWORDS[i].0, item.key);
            assert!(!ZALO_EMOJI_KEYWORDS[i].1.trim().is_empty());
        }
        assert_eq!(actual_counts, expected_counts);

        assert_eq!(ZALO_EMOJI_CATEGORIES[0], ("Cảm xúc", "Zalo", 42, 8));
        assert_eq!(ZALO_EMOJI_CATEGORIES[7], ("Biểu tượng", "Symbols", 5, 11));
        assert_eq!(ZALO_EMOJI_CATEGORIES[8], ("Quốc gia", "Flags", 39, 40));
    }

    #[test]
    fn every_picker_item_round_trips_through_lookup_and_scanner() {
        for item in ZALO_PICKER_ITEMS {
            assert_eq!(
                lookup_zalo_emoji(item.key),
                Some((item.col, item.row, item.wire, item.is_zalo_custom)),
                "lookup_zalo_emoji failed for key {}",
                item.key
            );
            if item.is_zalo_custom {
                let spans = find_zalo_emoji_spans(item.key, true);
                assert_eq!(
                    spans,
                    vec![ZaloEmojiSpan {
                        start: 0,
                        end: item.key.len(),
                        col_row: Some((item.col, item.row)),
                        is_ascii_emoticon: true,
                    }],
                    "ASCII emoticon scan mismatch for {}",
                    item.key
                );
            } else {
                let spans = find_zalo_emoji_spans(item.wire, false);
                assert_eq!(
                    spans,
                    vec![ZaloEmojiSpan {
                        start: 0,
                        end: item.wire.len(),
                        col_row: Some((item.col, item.row)),
                        is_ascii_emoticon: false,
                    }],
                    "Unicode scan mismatch for {} ({})",
                    item.key,
                    item.wire
                );
            }
        }
    }

    #[test]
    fn uv_rect_has_half_texel_inset_and_no_bleed() {
        let uv1 = zalo_emoji_uv(1, 1);
        let w = (ZALO_EMOJI_SHEET_COLS * ZALO_EMOJI_CELL_PX) as f32;
        let h = (ZALO_EMOJI_SHEET_ROWS * ZALO_EMOJI_CELL_PX) as f32;
        assert!((uv1.min.x - 0.5 / w).abs() < 1e-7);
        assert!((uv1.min.y - 0.5 / h).abs() < 1e-7);
        assert!((uv1.max.x - 63.5 / w).abs() < 1e-7);
        assert!((uv1.max.y - 63.5 / h).abs() < 1e-7);

        let uv_smile = zalo_emoji_uv(42, 8);
        assert!(uv_smile.min.x > (41.0 * 64.0) / w);
        assert!(uv_smile.max.x < (42.0 * 64.0) / w);
        assert!(uv_smile.min.y > (7.0 * 64.0) / h);
        assert!(uv_smile.max.y < (8.0 * 64.0) / h);
    }

    #[test]
    fn lookup_handles_cases_hidden_fe0f_and_fe0e_suppression() {
        assert_eq!(lookup_zalo_emoji(":)"), Some((42, 8, ":)", true)));
        assert_eq!(lookup_zalo_emoji(":D"), Some((42, 1, ":d", true)));
        assert_eq!(lookup_zalo_emoji("/-HEART"), Some((43, 30, "/-heart", true)));
        assert_eq!(lookup_zalo_emoji(";8"), Some((43, 5, ";8", true)));
        assert_eq!(lookup_zalo_emoji(":-|"), Some((44, 5, ":-|", true)));
        assert_eq!(lookup_zalo_emoji(":+"), Some((44, 6, ":+", true)));
        assert_eq!(lookup_zalo_emoji(":HANCLAP"), Some((42, 32, ":hanclap", true)));
        assert_eq!(lookup_zalo_emoji(":grinning:"), Some((27, 21, "😀", false)));
        assert_eq!(lookup_zalo_emoji("😀"), Some((27, 21, "😀", false)));
        assert_eq!(lookup_zalo_emoji("❤"), Some((5, 11, "❤", false)));
        assert_eq!(lookup_zalo_emoji("❤️"), Some((5, 11, "❤", false)));
        assert_eq!(lookup_zalo_emoji("1\u{FE0F}\u{20E3}"), Some((33, 30, "1\u{FE0F}\u{20E3}", false)));
        assert_eq!(lookup_zalo_emoji("1\u{20E3}"), Some((33, 30, "1\u{FE0F}\u{20E3}", false)));
        assert_eq!(lookup_zalo_emoji("🇻🇳"), Some((39, 40, "🇻🇳", false)));
        assert_eq!(
            lookup_zalo_emoji("👩\u{200D}❤\u{FE0F}\u{200D}👩"),
            Some((40, 25, "👩\u{200D}❤\u{FE0F}\u{200D}👩", false))
        );
        assert_eq!(
            lookup_zalo_emoji("👩\u{200D}❤\u{200D}👩"),
            Some((40, 25, "👩\u{200D}❤\u{FE0F}\u{200D}👩", false))
        );

        assert_eq!(lookup_zalo_emoji("❤\u{FE0E}"), None);
        assert_eq!(lookup_zalo_emoji("1\u{FE0F}"), None);
        assert_eq!(lookup_zalo_emoji("1"), None);
        assert_eq!(lookup_zalo_emoji("★"), None);
        assert_eq!(lookup_zalo_emoji("✓"), None);
        assert_eq!(lookup_zalo_emoji("✕"), None);
        assert_eq!(lookup_zalo_emoji("♡"), None);
        assert_eq!(lookup_zalo_emoji("→"), None);
    }

    #[test]
    fn span_scanner_enforces_separator_rules_and_unicode_clusters() {
        assert!(find_zalo_emoji_spans("https://a.b 10:30 foo:)bar :):)foo", true).is_empty());

        let sample = ":) ok Hi :) :)😀 :)/-heart :)):)";
        let spans = find_zalo_emoji_spans(sample, true);
        let matched: Vec<(&str, bool)> = spans
            .iter()
            .map(|s| (&sample[s.start..s.end], s.is_ascii_emoticon))
            .collect();
        assert_eq!(
            matched,
            vec![
                (":)", true),
                (":)", true),
                (":)", true),
                ("😀", false),
                (":)", true),
                ("/-heart", true),
                (":))", true),
                (":)", true),
            ]
        );

        let no_ascii = find_zalo_emoji_spans(":) 😀!", false);
        assert_eq!(no_ascii.len(), 1);
        assert_eq!(&":) 😀!"[no_ascii[0].start..no_ascii[0].end], "😀");

        let modern_text = "🥹 👍🏽 🏳\u{FE0F}\u{200D}🌈 🇻🇳 1\u{FE0F}\u{20E3} ❤️ 🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
        let modern = find_zalo_emoji_spans(modern_text, false);
        let modern_strs: Vec<&str> = modern
            .iter()
            .map(|s| &modern_text[s.start..s.end])
            .collect();
        assert_eq!(
            modern_strs,
            vec![
                "🥹",
                "👍🏽",
                "🏳\u{FE0F}\u{200D}🌈",
                "🇻🇳",
                "1\u{FE0F}\u{20E3}",
                "❤️",
                "🏴\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
            ]
        );
        assert_eq!(modern[0].col_row, None);
        assert_eq!(modern[1].col_row, None);
        assert_eq!(modern[2].col_row, None);
        assert_eq!(modern[3].col_row, Some((39, 40)));
        assert_eq!(modern[4].col_row, Some((33, 30)));
        assert_eq!(modern[5].col_row, Some((5, 11)));
        assert_eq!(modern[6].col_row, None);

        let plain_symbols = "★ ✓ ✕ ✗ ♡ ♢ ♪ ♫ • → ← ↑ ↓ ❤\u{FE0E} ⭐\u{FE0E}";
        assert!(find_zalo_emoji_spans(plain_symbols, true).is_empty());
        assert!(!contains_zalo_emoji_or_emoticon(plain_symbols, true));
        assert!(!contains_zalo_emoji_or_emoticon("Xin chào Việt Nam 10:30", true));
        assert!(contains_zalo_emoji_or_emoticon("Hi :)", true));
        assert!(!contains_zalo_emoji_or_emoticon("Hi :)", false));
    }

    #[test]
    fn emoji_only_counter_and_vietnamese_search_work() {
        assert_eq!(count_emoji_only_message("", true), 0);
        assert_eq!(count_emoji_only_message("   \n\t ", true), 0);
        assert_eq!(count_emoji_only_message("Hi 😀", true), 0);
        assert_eq!(count_emoji_only_message("😀 😂 :)", true), 3);
        assert_eq!(count_emoji_only_message("😀 😂 :)", false), 0);
        assert_eq!(count_emoji_only_message("👍🏽\n🇻🇳", false), 2);
        assert_eq!(count_emoji_only_message("★", true), 0);

        assert_eq!(search_zalo_picker_items("").len(), 1381);

        let cuoi_plain = search_zalo_picker_items("cuoi");
        let cuoi_diac = search_zalo_picker_items("cười");
        assert!(!cuoi_plain.is_empty());
        assert_eq!(
            cuoi_plain.iter().map(|e| e.key).collect::<Vec<_>>(),
            cuoi_diac.iter().map(|e| e.key).collect::<Vec<_>>()
        );
        assert!(cuoi_plain.iter().any(|e| e.key == ":)"));
        assert!(cuoi_plain.iter().any(|e| e.wire == "😀"));

        let tim = search_zalo_picker_items("trai tim");
        assert!(tim.iter().any(|e| e.key == "/-heart"));
        assert!(tim.iter().any(|e| e.key == ":heart:"));

        let vn = search_zalo_picker_items("viet nam");
        assert!(vn.iter().any(|e| e.key == ":flag-vn:"));
    }
}
