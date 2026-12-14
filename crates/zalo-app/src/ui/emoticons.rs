use egui::ColorImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmojiEntry {
    pub glyph: &'static str,
    pub category: &'static str,
    pub keywords_vi: &'static str,
    pub keywords_en: &'static str,
}

pub const EMOJI_CATEGORY_ORDER: &[&str] = &[
    "Cảm xúc",
    "Cử chỉ",
    "Trái tim & Biểu tượng",
    "Công việc & Học tập",
    "Ăn uống",
    "Hoạt động & Khác",
];

const fn entry(
    glyph: &'static str,
    category: &'static str,
    keywords_vi: &'static str,
    keywords_en: &'static str,
) -> EmojiEntry {
    EmojiEntry {
        glyph,
        category,
        keywords_vi,
        keywords_en,
    }
}

const CAT_EMOTION: &str = "Cảm xúc";
const CAT_GESTURE: &str = "Cử chỉ";
const CAT_HEART: &str = "Trái tim & Biểu tượng";
const CAT_WORK: &str = "Công việc & Học tập";
const CAT_FOOD: &str = "Ăn uống";
const CAT_OTHER: &str = "Hoạt động & Khác";

pub const EMOJI_CATALOG: &[EmojiEntry] = &[
    // Cảm xúc (76)
    entry("😀", CAT_EMOTION, "cười, vui, mặt cười, rạng rỡ", "grinning, smile, happy"),
    entry("😃", CAT_EMOTION, "cười lớn, vui vẻ, hào hứng", "smiley, happy, joy"),
    entry("😄", CAT_EMOTION, "cười tươi, hớn hở, vui", "smile, cheerful, laugh"),
    entry("😁", CAT_EMOTION, "cười nhe răng, khoái chí, tươi", "grin, beaming, happy"),
    entry("😆", CAT_EMOTION, "cười híp mắt, haha, sảng khoái", "laughing, haha, xd"),
    entry("😅", CAT_EMOTION, "cười trừ, mồ hôi, ngượng, hú hồn", "sweat smile, nervous, relief"),
    entry("🤣", CAT_EMOTION, "cười lăn lộn, cười sặc, haha", "rofl, laugh, hilarious"),
    entry("😂", CAT_EMOTION, "cười ra nước mắt, cười chảy nước mắt, haha", "joy, tears, lol"),
    entry("🙂", CAT_EMOTION, "mỉm cười, cười nhẹ, thân thiện", "slightly smiling, polite"),
    entry("🙃", CAT_EMOTION, "cười ngược, trêu chọc, bó tay", "upside down, silly"),
    entry("😉", CAT_EMOTION, "nháy mắt, tinh nghịch, gợi ý", "wink, flirt"),
    entry("😊", CAT_EMOTION, "cười hiền, đỏ mặt, dễ thương, vui", "blush, smile, warm"),
    entry("😇", CAT_EMOTION, "thiên thần, ngây thơ, ngoan", "innocent, angel, halo"),
    entry("🥰", CAT_EMOTION, "yêu thương, hạnh phúc, trái tim, ấm áp", "smiling hearts, love, adore"),
    entry("😍", CAT_EMOTION, "mắt trái tim, mê mẩn, yêu thích", "heart eyes, crush, love"),
    entry("🤩", CAT_EMOTION, "ngôi sao, phấn khích, ngưỡng mộ", "star struck, amazed, wow"),
    entry("😘", CAT_EMOTION, "hôn gió, gửi nụ hôn, yêu", "kissing heart, kiss, love"),
    entry("😗", CAT_EMOTION, "hôn, chu mỏ, dễ thương", "kissing, kiss"),
    entry("😚", CAT_EMOTION, "hôn nhắm mắt, ngại ngùng", "kissing closed eyes, sweet"),
    entry("🥲", CAT_EMOTION, "cười mỉm rơi lệ, cảm động, rưng rưng", "smiling tear, touched, bittersweet"),
    entry("😋", CAT_EMOTION, "ngon miệng, thèm ăn, lè lưỡi", "yum, delicious, tasty"),
    entry("😛", CAT_EMOTION, "lè lưỡi, trêu, tinh nghịch", "tongue, playful"),
    entry("😜", CAT_EMOTION, "nháy mắt lè lưỡi, nhí nhảnh", "winking tongue, crazy"),
    entry("🤪", CAT_EMOTION, "lầy lội, hài hước, ngộ nghĩnh", "zany, goofy, silly"),
    entry("😝", CAT_EMOTION, "nhắm mắt lè lưỡi, nghịch ngợm", "squinting tongue, teasing"),
    entry("🤑", CAT_EMOTION, "mắt tiền, giàu có, phát tài", "money mouth, rich"),
    entry("🤗", CAT_EMOTION, "ôm, dang tay ôm, chào đón", "hug, hugging, warm"),
    entry("🤭", CAT_EMOTION, "che miệng cười, ngại, bí mật", "hand over mouth, giggle, oops"),
    entry("🫢", CAT_EMOTION, "che miệng ngạc nhiên, hốt hoảng", "open eyes hand over mouth, gasp"),
    entry("🫣", CAT_EMOTION, "hé mắt nhìn, ngại ngùng, hồi hộp", "peeking eye, shy"),
    entry("🤫", CAT_EMOTION, "suỵt, im lặng, bí mật", "shushing, quiet, secret"),
    entry("🤔", CAT_EMOTION, "suy nghĩ, thắc mắc, đắn đo", "thinking, hmm, ponder"),
    entry("🫡", CAT_EMOTION, "chào nghiêm, tuân lệnh, kính chào", "salute, respect, yes sir"),
    entry("🤐", CAT_EMOTION, "khóa miệng, giữ bí mật, im lặng", "zipper mouth, secret"),
    entry("🤨", CAT_EMOTION, "nhướng mày, nghi ngờ, khó hiểu", "raised eyebrow, skeptical"),
    entry("😐", CAT_EMOTION, "vô cảm, bình thường, đơ", "neutral, poker face"),
    entry("😑", CAT_EMOTION, "chán nản, cạn lời, vô cảm", "expressionless, blank"),
    entry("😶", CAT_EMOTION, "không nói nên lời, im lặng", "no mouth, speechless"),
    entry("😏", CAT_EMOTION, "cười nhếch mép, tự tin, gian manh", "smirk, smug"),
    entry("😒", CAT_EMOTION, "lườm, không hài lòng, chán", "unamused, side eye"),
    entry("🙄", CAT_EMOTION, "đảo mắt, ngán ngẩm, bó tay", "eye roll, annoyed"),
    entry("😬", CAT_EMOTION, "cười gượng, bối rối, căng thẳng", "grimace, awkward"),
    entry("🤥", CAT_EMOTION, "nói dối, mũi dài, xạo", "lying, pinocchio"),
    entry("😌", CAT_EMOTION, "nhẹ nhõm, bình yên, thư giãn", "relieved, calm, peaceful"),
    entry("😔", CAT_EMOTION, "buồn bã, trầm tư, thất vọng", "pensive, sad, down"),
    entry("😪", CAT_EMOTION, "buồn ngủ, ngái ngủ, mệt", "sleepy, tired"),
    entry("🤤", CAT_EMOTION, "chảy nước miếng, thèm thuồng", "drooling, craving"),
    entry("😴", CAT_EMOTION, "ngủ, ngủ ngon, khò khò", "sleeping, zzz, sleep"),
    entry("😷", CAT_EMOTION, "đeo khẩu trang, ốm, bệnh", "mask, sick, health"),
    entry("🤒", CAT_EMOTION, "sốt, cặp nhiệt độ, ốm", "thermometer, fever, sick"),
    entry("🤕", CAT_EMOTION, "băng đầu, bị thương, đau", "head bandage, hurt"),
    entry("🤢", CAT_EMOTION, "buồn nôn, khó chịu, chóng mặt", "nauseated, sick"),
    entry("🤮", CAT_EMOTION, "nôn ói, ghê sợ", "vomiting, gross"),
    entry("🤧", CAT_EMOTION, "hắt hơi, sổ mũi, cảm cúm", "sneezing, cold, tissue"),
    entry("🥵", CAT_EMOTION, "nóng nực, đổ mồ hôi, oi bức", "hot, sweating, heat"),
    entry("🥶", CAT_EMOTION, "lạnh cóng, đóng băng, run", "cold, freezing, chill"),
    entry("🥴", CAT_EMOTION, "chóng mặt, say xỉn, choáng", "woozy, dizzy, drunk"),
    entry("😵", CAT_EMOTION, "choáng váng, ngất xỉu, hoa mắt", "dizzy, knocked out"),
    entry("🤯", CAT_EMOTION, "nổ não, kinh ngạc, sốc", "exploding head, mind blown"),
    entry("🤠", CAT_EMOTION, "cao bồi, đội mũ, phóng khoáng", "cowboy, hat"),
    entry("🥳", CAT_EMOTION, "tiệc tùng, chúc mừng, sinh nhật", "party, celebrate, birthday"),
    entry("🥸", CAT_EMOTION, "ngụy trang, đeo kính râu", "disguised, incognito"),
    entry("😎", CAT_EMOTION, "ngầu, đeo kính râm, chất", "sunglasses, cool"),
    entry("🤓", CAT_EMOTION, "mọt sách, đeo kính, thông thái", "nerd, glasses, smart"),
    entry("🧐", CAT_EMOTION, "kính lúp, soi xét, nghiên cứu", "monocle, inspect"),
    entry("😕", CAT_EMOTION, "bối rối, phân vân, khó xử", "confused, unsure"),
    entry("😟", CAT_EMOTION, "lo lắng, bất an, buồn", "worried, anxious"),
    entry("🙁", CAT_EMOTION, "hơi buồn, xị mặt", "slightly frowning, sad"),
    entry("😮", CAT_EMOTION, "há hốc, ngạc nhiên, ồ", "open mouth, wow, surprised"),
    entry("😯", CAT_EMOTION, "ngỡ ngàng, sửng sốt", "hushed, stunned"),
    entry("😲", CAT_EMOTION, "kinh ngạc, bất ngờ, sốc", "astonished, shocked"),
    entry("😳", CAT_EMOTION, "đỏ mặt, ngượng ngùng, bất ngờ", "flushed, embarrassed"),
    entry("🥺", CAT_EMOTION, "mắt long lanh, năn nỉ, thương", "pleading, puppy eyes"),
    entry("🥹", CAT_EMOTION, "rưng rưng, xúc động, biết ơn", "holding back tears, moved"),
    entry("😢", CAT_EMOTION, "khóc, rơi lệ, buồn", "cry, tear, sad"),
    entry("😭", CAT_EMOTION, "khóc lớn, khóc nức nở, buồn thảm", "sob, loud cry, sad"),
    entry("😤", CAT_EMOTION, "hậm hực, bực bội, phì khói", "triumph, huff, frustrated"),
    entry("😠", CAT_EMOTION, "tức giận, cau có, bực", "angry, mad"),
    entry("😡", CAT_EMOTION, "giận dữ, phẫn nộ, đỏ mặt", "pouting, rage, furious"),
    entry("🤬", CAT_EMOTION, "chửi thề, nổi điên, tức tối", "cursing, furious"),
    entry("😈", CAT_EMOTION, "tiểu quỷ, tinh ranh, cười gian", "smiling imp, devil"),
    entry("💀", CAT_EMOTION, "đầu lâu, chết cười, cạn lời", "skull, dead"),
    entry("👻", CAT_EMOTION, "con ma, hù, halloween", "ghost, boo"),
    entry("🤖", CAT_EMOTION, "người máy, robot, tự động", "robot, bot"),

    // Cử chỉ (38)
    entry("👍", CAT_GESTURE, "thích, đồng ý, tuyệt vời, ok", "thumbs up, like, approve"),
    entry("👎", CAT_GESTURE, "không thích, chê, phản đối", "thumbs down, dislike"),
    entry("👌", CAT_GESTURE, "ok, đồng ý, chuẩn, hoàn hảo", "ok hand, perfect"),
    entry("🤌", CAT_GESTURE, "chụm tay, tinh tế, ý kiến", "pinched fingers, chef kiss"),
    entry("🤏", CAT_GESTURE, "chút xíu, nhỏ xíu, một tí", "pinching hand, tiny"),
    entry("✌️", CAT_GESTURE, "chữ v, hòa bình, chiến thắng, hi", "victory, peace, two"),
    entry("🤞", CAT_GESTURE, "chúc may mắn, đan ngón tay", "crossed fingers, luck"),
    entry("🫰", CAT_GESTURE, "bắn tim, thả tim, hàn quốc", "finger heart, snap"),
    entry("🤟", CAT_GESTURE, "yêu bạn, rock, cử chỉ tay", "love you gesture"),
    entry("🤘", CAT_GESTURE, "rock, hết mình, ngầu", "rock on, horns"),
    entry("🤙", CAT_GESTURE, "gọi điện, alo, thoải mái", "call me, shaka"),
    entry("👈", CAT_GESTURE, "chỉ trái, bên trái", "point left"),
    entry("👉", CAT_GESTURE, "chỉ phải, bên phải", "point right"),
    entry("👆", CAT_GESTURE, "chỉ lên, ở trên", "point up"),
    entry("👇", CAT_GESTURE, "chỉ xuống, ở dưới", "point down"),
    entry("☝️", CAT_GESTURE, "giơ một ngón, chú ý, số 1", "index pointing up, one"),
    entry("👋", CAT_GESTURE, "vẫy tay, xin chào, tạm biệt", "wave, hello, bye"),
    entry("🤚", CAT_GESTURE, "giơ tay, dừng lại", "raised back of hand, stop"),
    entry("🖐️", CAT_GESTURE, "xòe bàn tay, năm ngón, hi", "hand splayed, five"),
    entry("✋", CAT_GESTURE, "dừng lại, giơ tay, đập tay", "raised hand, stop, high five"),
    entry("🖖", CAT_GESTURE, "chào vulcan, tay", "vulcan salute"),
    entry("👏", CAT_GESTURE, "vỗ tay, hoan hô, chúc mừng", "clap, applause, bravo"),
    entry("🙌", CAT_GESTURE, "tung hô, tuyệt vời, ăn mừng", "raising hands, hooray"),
    entry("🫶", CAT_GESTURE, "thả tim hai tay, trái tim, yêu", "heart hands, love"),
    entry("👐", CAT_GESTURE, "mở rộng vòng tay, đón nhận", "open hands"),
    entry("🤲", CAT_GESTURE, "nâng niu, cầu nguyện, hai tay", "palms up together"),
    entry("🤝", CAT_GESTURE, "bắt tay, hợp tác, thỏa thuận", "handshake, deal, agree"),
    entry("🙏", CAT_GESTURE, "cảm ơn, xin lỗi, cầu nguyện, lạy", "pray, thanks, please"),
    entry("✍️", CAT_GESTURE, "viết, ký tên, ghi chú", "writing hand, sign"),
    entry("💅", CAT_GESTURE, "sơn móng tay, làm đẹp, sang chảnh", "nail polish, fabulous"),
    entry("💪", CAT_GESTURE, "cơ bắp, mạnh mẽ, cố lên", "muscle, strong, flex"),
    entry("👀", CAT_GESTURE, "đôi mắt, hóng, nhìn xem", "eyes, look, watching"),
    entry("👁️", CAT_GESTURE, "mắt, quan sát, theo dõi", "eye, watch"),
    entry("🧠", CAT_GESTURE, "bộ não, thông minh, suy nghĩ", "brain, smart, think"),
    entry("🫂", CAT_GESTURE, "ôm ấp, an ủi, chia sẻ", "people hugging, hug"),
    entry("🙋", CAT_GESTURE, "giơ tay phát biểu, xin hỏi", "raising hand, question"),
    entry("🙆", CAT_GESTURE, "đồng ý, ok, vòng tay", "person gesturing ok"),
    entry("🙅", CAT_GESTURE, "không đồng ý, từ chối, không", "person gesturing no"),
    entry("🤷", CAT_GESTURE, "nhún vai, không biết, chịu", "shrug, dunno"),

    // Trái tim & Biểu tượng (43)
    entry("❤️", CAT_HEART, "trái tim, tim đỏ, yêu, thích, tim", "red heart, heart, love"),
    entry("🩷", CAT_HEART, "trái tim hồng, tim, dễ thương", "pink heart, cute, love"),
    entry("🧡", CAT_HEART, "trái tim cam, ấm áp, tim", "orange heart, warm"),
    entry("💛", CAT_HEART, "trái tim vàng, tình bạn, tim", "yellow heart, friendship"),
    entry("💚", CAT_HEART, "trái tim xanh lá, hy vọng, tim", "green heart, nature"),
    entry("💙", CAT_HEART, "trái tim xanh dương, tin tưởng, tim", "blue heart, trust"),
    entry("🩵", CAT_HEART, "trái tim xanh ngọc, nhẹ nhàng, tim", "light blue heart"),
    entry("💜", CAT_HEART, "trái tim tím, thủy chung, tim", "purple heart"),
    entry("🤎", CAT_HEART, "trái tim nâu, tim", "brown heart"),
    entry("🖤", CAT_HEART, "trái tim đen, ngầu, tim", "black heart"),
    entry("🩶", CAT_HEART, "trái tim xám, tim", "grey heart"),
    entry("🤍", CAT_HEART, "trái tim trắng, thuần khiết, tim", "white heart, pure"),
    entry("💔", CAT_HEART, "tan vỡ, trái tim tan vỡ, thất tình", "broken heart, heartbreak"),
    entry("❤️‍🔥", CAT_HEART, "tim rực cháy, đam mê, nhiệt huyết", "heart on fire, passion"),
    entry("❤️‍🩹", CAT_HEART, "chữa lành, băng bó trái tim", "mending heart, heal"),
    entry("❣️", CAT_HEART, "dấu chấm than trái tim, yêu", "heart exclamation"),
    entry("💕", CAT_HEART, "hai trái tim, tình yêu, đôi tim", "two hearts, love"),
    entry("💞", CAT_HEART, "trái tim xoay, rung động", "revolving hearts"),
    entry("💓", CAT_HEART, "tim đập, hồi hộp, yêu", "beating heart"),
    entry("💗", CAT_HEART, "trái tim lớn dần, hạnh phúc", "growing heart"),
    entry("💖", CAT_HEART, "trái tim lấp lánh, rực rỡ", "sparkling heart"),
    entry("💘", CAT_HEART, "mũi tên xuyên tim, trúng tiếng sét", "heart arrow, cupid"),
    entry("💝", CAT_HEART, "hộp quà trái tim, tặng quà", "heart ribbon, gift"),
    entry("💟", CAT_HEART, "biểu tượng trái tim", "heart decoration"),
    entry("✨", CAT_HEART, "lấp lánh, phép màu, mới mẻ", "sparkles, magic, shine"),
    entry("🎉", CAT_HEART, "pháo giấy, chúc mừng, ăn mừng", "tada, party, congrats"),
    entry("🎊", CAT_HEART, "quả cầu pháo hoa, lễ hội", "confetti ball, celebrate"),
    entry("🔥", CAT_HEART, "ngọn lửa, cháy, hot, xuất sắc", "fire, lit, hot"),
    entry("⭐", CAT_HEART, "ngôi sao, đánh giá, nổi bật", "star, favorite"),
    entry("🌟", CAT_HEART, "sao sáng, tỏa sáng, tuyệt", "glowing star, bright"),
    entry("💫", CAT_HEART, "chóng mặt, ngôi sao bay", "dizzy star"),
    entry("⚡", CAT_HEART, "tia chớp, nhanh, năng lượng", "zap, lightning, fast"),
    entry("💥", CAT_HEART, "bùng nổ, va chạm, ấn tượng", "boom, collision"),
    entry("💯", CAT_HEART, "một trăm điểm, hoàn hảo, chuẩn", "100, hundred, perfect"),
    entry("✅", CAT_HEART, "hoàn thành, đúng, duyệt, tích xanh", "check mark, done, ok"),
    entry("❌", CAT_HEART, "sai, hủy, từ chối, dấu nhân", "cross mark, no, cancel"),
    entry("⚠️", CAT_HEART, "cảnh báo, chú ý, nguy hiểm", "warning, alert"),
    entry("❓", CAT_HEART, "dấu hỏi, thắc mắc, hỏi", "question mark"),
    entry("❗", CAT_HEART, "chấm than, quan trọng, khẩn", "exclamation, important"),
    entry("🔔", CAT_HEART, "chuông, thông báo, nhắc nhở", "bell, notification"),
    entry("🔕", CAT_HEART, "tắt chuông, im lặng", "bell slash, mute"),
    entry("💬", CAT_HEART, "bong bóng chat, tin nhắn, nói", "speech balloon, chat"),
    entry("💭", CAT_HEART, "suy nghĩ, mơ mộng", "thought balloon"),

    // Công việc & Học tập (43)
    entry("💼", CAT_WORK, "cặp công sở, công việc, đi làm", "briefcase, work, business"),
    entry("💻", CAT_WORK, "máy tính xách tay, laptop, làm việc", "laptop, computer, code"),
    entry("🖥️", CAT_WORK, "máy tính để bàn, màn hình", "desktop, monitor"),
    entry("⌨️", CAT_WORK, "bàn phím, gõ phím", "keyboard, typing"),
    entry("🖱️", CAT_WORK, "chuột máy tính", "computer mouse"),
    entry("📱", CAT_WORK, "điện thoại, di động, nhắn tin", "mobile phone, smartphone"),
    entry("☎️", CAT_WORK, "điện thoại bàn, gọi điện", "telephone, call"),
    entry("📞", CAT_WORK, "ống nghe, gọi điện, liên hệ", "phone receiver, call"),
    entry("📧", CAT_WORK, "thư điện tử, email", "email, mail"),
    entry("📩", CAT_WORK, "thư đến, hộp thư", "envelope arrow, inbox"),
    entry("📨", CAT_WORK, "gửi thư, tin nhắn đến", "incoming envelope"),
    entry("📝", CAT_WORK, "ghi chú, viết bài, biên bản", "memo, note, edit"),
    entry("📄", CAT_WORK, "tài liệu, trang giấy, file", "page, document, file"),
    entry("📃", CAT_WORK, "văn bản, hợp đồng, giấy tờ", "page curl, document"),
    entry("📑", CAT_WORK, "đánh dấu trang, tài liệu", "bookmark tabs"),
    entry("📊", CAT_WORK, "biểu đồ cột, thống kê, báo cáo", "bar chart, analytics"),
    entry("📈", CAT_WORK, "tăng trưởng, biểu đồ đi lên", "chart increasing, growth"),
    entry("📉", CAT_WORK, "giảm sút, biểu đồ đi xuống", "chart decreasing"),
    entry("📌", CAT_WORK, "ghim, đính ghim, quan trọng", "pushpin, pin"),
    entry("📍", CAT_WORK, "vị trí, địa điểm, ghim bản đồ", "round pushpin, location"),
    entry("📎", CAT_WORK, "kẹp giấy, đính kèm tệp", "paperclip, attach"),
    entry("🔗", CAT_WORK, "liên kết, đường dẫn, kết nối", "link, url, chain"),
    entry("✂️", CAT_WORK, "cái kéo, cắt", "scissors, cut"),
    entry("📏", CAT_WORK, "thước kẻ, đo đạc", "straight ruler"),
    entry("📐", CAT_WORK, "ê ke, kỹ thuật, hình học", "triangular ruler"),
    entry("📁", CAT_WORK, "thư mục, tập tin", "file folder"),
    entry("📂", CAT_WORK, "mở thư mục, hồ sơ", "open file folder"),
    entry("🗂️", CAT_WORK, "phân loại hồ sơ, thẻ", "card index dividers"),
    entry("📅", CAT_WORK, "lịch, ngày tháng, hẹn", "calendar, date, schedule"),
    entry("📆", CAT_WORK, "lịch xé, kế hoạch", "tear off calendar"),
    entry("⏰", CAT_WORK, "đồng hồ báo thức, nhắc hẹn, giờ", "alarm clock, reminder"),
    entry("⏱️", CAT_WORK, "đồng hồ bấm giờ, thời gian", "stopwatch, timer"),
    entry("⏳", CAT_WORK, "đồng hồ cát, chờ đợi, tự xóa", "hourglass, waiting"),
    entry("🔒", CAT_WORK, "ổ khóa, bảo mật, riêng tư, ẩn", "locked, privacy, security"),
    entry("🔑", CAT_WORK, "chìa khóa, mật khẩu, truy cập", "key, password"),
    entry("💡", CAT_WORK, "bóng đèn, ý tưởng, sáng kiến", "light bulb, idea"),
    entry("🔍", CAT_WORK, "kính lúp, tìm kiếm, tra cứu", "magnifying glass, search"),
    entry("📚", CAT_WORK, "sách, học tập, thư viện", "books, study, read"),
    entry("📖", CAT_WORK, "sách mở, đọc sách, tài liệu", "open book, reading"),
    entry("🎓", CAT_WORK, "mũ tốt nghiệp, đại học, học tập", "graduation cap, school"),
    entry("🏆", CAT_WORK, "cúp vô địch, thành tích, giải thưởng", "trophy, win, award"),
    entry("🥇", CAT_WORK, "huy chương vàng, hạng nhất", "first place medal, gold"),
    entry("🎯", CAT_WORK, "mục tiêu, hồng tâm, chính xác", "bullseye, target, goal"),

    // Ăn uống (53)
    entry("☕", CAT_FOOD, "cà phê, tách trà, giải lao", "coffee, cafe, hot drink"),
    entry("🍵", CAT_FOOD, "trà xanh, trà nóng, thưởng trà", "tea, matcha, cup"),
    entry("🧋", CAT_FOOD, "trà sữa, trân châu, đồ uống", "bubble tea, boba"),
    entry("🥤", CAT_FOOD, "nước ngọt, ly có ống hút", "cup with straw, soda"),
    entry("🍺", CAT_FOOD, "bia, cốc bia, nhậu", "beer, mug"),
    entry("🍻", CAT_FOOD, "cụng ly bia, chúc mừng, zô", "beers, cheers"),
    entry("🥂", CAT_FOOD, "cụng ly sâm panh, chúc mừng", "clinking glasses, toast"),
    entry("🍷", CAT_FOOD, "rượu vang, ly rượu", "wine glass"),
    entry("🍾", CAT_FOOD, "sâm panh, khai tiệc, ăn mừng", "champagne, celebrate"),
    entry("🍸", CAT_FOOD, "cocktail, đồ uống", "cocktail glass"),
    entry("🍹", CAT_FOOD, "nước ép nhiệt đới, cocktail", "tropical drink"),
    entry("🍽️", CAT_FOOD, "bàn ăn, dao dĩa, bữa ăn", "fork knife plate, dining"),
    entry("🍜", CAT_FOOD, "mì, phở, bún, tô mì nóng", "steaming bowl, noodles, pho"),
    entry("🍲", CAT_FOOD, "nồi lẩu, canh, súp", "pot of food, hotpot, stew"),
    entry("🍛", CAT_FOOD, "cơm cà ri, cơm đĩa", "curry rice"),
    entry("🍱", CAT_FOOD, "hộp cơm, cơm trưa văn phòng", "bento box, lunch"),
    entry("🍣", CAT_FOOD, "sushi, hải sản, nhật bản", "sushi"),
    entry("🍤", CAT_FOOD, "tôm chiên, tôm", "fried shrimp"),
    entry("🥟", CAT_FOOD, "há cảo, bánh xếp, sủi cảo", "dumpling"),
    entry("🍙", CAT_FOOD, "cơm nắm", "rice ball"),
    entry("🍚", CAT_FOOD, "bát cơm, cơm trắng", "cooked rice"),
    entry("🍞", CAT_FOOD, "bánh mì gối, bánh mì", "bread"),
    entry("🥐", CAT_FOOD, "bánh sừng bò", "croissant"),
    entry("🥖", CAT_FOOD, "bánh mì dài, bánh mì việt nam", "baguette bread"),
    entry("🥨", CAT_FOOD, "bánh quy xoắn", "pretzel"),
    entry("🧀", CAT_FOOD, "phô mai", "cheese wedge"),
    entry("🍔", CAT_FOOD, "bánh mì kẹp thịt, burger", "hamburger, burger"),
    entry("🍟", CAT_FOOD, "khoai tây chiên", "french fries"),
    entry("🍕", CAT_FOOD, "bánh pizza", "pizza"),
    entry("🌭", CAT_FOOD, "xúc xích kẹp bánh mì", "hot dog"),
    entry("🥪", CAT_FOOD, "bánh mì kẹp, sandwich", "sandwich"),
    entry("🌮", CAT_FOOD, "bánh taco", "taco"),
    entry("🌯", CAT_FOOD, "bánh cuộn", "burrito"),
    entry("🥗", CAT_FOOD, "salad, rau trộn", "green salad"),
    entry("🍰", CAT_FOOD, "bánh kem, bánh ngọt", "shortcake, cake"),
    entry("🎂", CAT_FOOD, "bánh sinh nhật, chúc mừng sinh nhật", "birthday cake"),
    entry("🧁", CAT_FOOD, "bánh cupcake, bánh nhỏ", "cupcake"),
    entry("🍪", CAT_FOOD, "bánh quy", "cookie"),
    entry("🍩", CAT_FOOD, "bánh rán vòng, donut", "doughnut"),
    entry("🍫", CAT_FOOD, "sô cô la", "chocolate bar"),
    entry("🍬", CAT_FOOD, "kẹo ngọt", "candy"),
    entry("🍦", CAT_FOOD, "kem ốc quế, kem", "soft ice cream"),
    entry("🍉", CAT_FOOD, "dưa hấu", "watermelon"),
    entry("🍊", CAT_FOOD, "quả cam, quýt", "tangerine, orange"),
    entry("🍋", CAT_FOOD, "quả chanh vàng", "lemon"),
    entry("🍌", CAT_FOOD, "quả chuối", "banana"),
    entry("🍍", CAT_FOOD, "quả dứa, thơm", "pineapple"),
    entry("🥭", CAT_FOOD, "quả xoài", "mango"),
    entry("🍓", CAT_FOOD, "quả dâu tây", "strawberry"),
    entry("🍒", CAT_FOOD, "quả anh đào, cherry", "cherries"),
    entry("🍑", CAT_FOOD, "quả đào", "peach"),
    entry("🥑", CAT_FOOD, "quả bơ", "avocado"),
    entry("🍅", CAT_FOOD, "quả cà chua", "tomato"),

    // Hoạt động & Khác (58)
    entry("🐶", CAT_OTHER, "con chó, cún cưng", "dog, puppy"),
    entry("🐱", CAT_OTHER, "con mèo, mèo con", "cat, kitty"),
    entry("🐭", CAT_OTHER, "con chuột", "mouse"),
    entry("🐹", CAT_OTHER, "chuột hamster", "hamster"),
    entry("🐰", CAT_OTHER, "con thỏ", "rabbit, bunny"),
    entry("🦊", CAT_OTHER, "con cáo", "fox"),
    entry("🐻", CAT_OTHER, "con gấu", "bear"),
    entry("🐼", CAT_OTHER, "gấu trúc", "panda"),
    entry("🐨", CAT_OTHER, "gấu túi koala", "koala"),
    entry("🐯", CAT_OTHER, "con hổ, cọp", "tiger"),
    entry("🦁", CAT_OTHER, "sư tử", "lion"),
    entry("🐮", CAT_OTHER, "con bò", "cow"),
    entry("🐷", CAT_OTHER, "con heo, lợn", "pig"),
    entry("🐸", CAT_OTHER, "con ếch", "frog"),
    entry("🐵", CAT_OTHER, "con khỉ", "monkey"),
    entry("🐔", CAT_OTHER, "con gà", "chicken"),
    entry("🐧", CAT_OTHER, "chim cánh cụt", "penguin"),
    entry("🐦", CAT_OTHER, "con chim", "bird"),
    entry("🦉", CAT_OTHER, "chim cú mèo, thức khuya", "owl"),
    entry("🐝", CAT_OTHER, "con ong, chăm chỉ", "honeybee, bee"),
    entry("🦋", CAT_OTHER, "con bướm", "butterfly"),
    entry("🌸", CAT_OTHER, "hoa anh đào, hoa hồng nhạt", "cherry blossom, flower"),
    entry("🌹", CAT_OTHER, "hoa hồng, tặng hoa, lãng mạn", "rose, flower"),
    entry("🌺", CAT_OTHER, "hoa dâm bụt, hoa đỏ", "hibiscus, flower"),
    entry("🌻", CAT_OTHER, "hoa hướng dương, mặt trời", "sunflower"),
    entry("🌼", CAT_OTHER, "hoa cúc, bông hoa", "blossom"),
    entry("🌷", CAT_OTHER, "hoa tulip", "tulip"),
    entry("🍀", CAT_OTHER, "cỏ bốn lá, may mắn", "four leaf clover, lucky"),
    entry("🌿", CAT_OTHER, "cành lá, xanh mát", "herb, leaf"),
    entry("🌱", CAT_OTHER, "mầm cây, chồi non", "seedling, sprout"),
    entry("🌳", CAT_OTHER, "cây xanh, thiên nhiên", "tree"),
    entry("☀️", CAT_OTHER, "mặt trời, nắng, buổi sáng", "sun, sunny, morning"),
    entry("🌤️", CAT_OTHER, "nắng nhẹ, nhiều mây", "sun behind small cloud"),
    entry("⛅", CAT_OTHER, "mây, thời tiết", "sun behind cloud"),
    entry("🌧️", CAT_OTHER, "trời mưa, mưa rào", "rain, cloud with rain"),
    entry("🌈", CAT_OTHER, "cầu vồng, tươi sáng", "rainbow"),
    entry("❄️", CAT_OTHER, "bông tuyết, mùa đông, lạnh", "snowflake, winter, cold"),
    entry("🌙", CAT_OTHER, "mặt trăng, buổi tối, chúc ngủ ngon", "crescent moon, night"),
    entry("🚀", CAT_OTHER, "tên lửa, phóng, tăng tốc, triển khai", "rocket, launch, fast"),
    entry("✈️", CAT_OTHER, "máy bay, du lịch, công tác", "airplane, travel, flight"),
    entry("🚗", CAT_OTHER, "xe hơi, ô tô, di chuyển", "car, automobile"),
    entry("🚕", CAT_OTHER, "xe taxi", "taxi"),
    entry("🚲", CAT_OTHER, "xe đạp, thể thao", "bicycle, bike"),
    entry("🏠", CAT_OTHER, "ngôi nhà, về nhà", "house, home"),
    entry("🏢", CAT_OTHER, "tòa nhà, công ty, văn phòng", "office building, company"),
    entry("🎁", CAT_OTHER, "hộp quà, tặng quà, sinh nhật", "wrapped gift, present"),
    entry("🎈", CAT_OTHER, "bóng bay, lễ hội", "balloon, party"),
    entry("🎀", CAT_OTHER, "chiếc nơ, trang trí", "ribbon"),
    entry("🎵", CAT_OTHER, "nốt nhạc, âm nhạc", "musical note, music"),
    entry("🎶", CAT_OTHER, "giai điệu, nghe nhạc, hát", "notes, music, song"),
    entry("⚽", CAT_OTHER, "bóng đá, thể thao", "soccer ball, football"),
    entry("🏀", CAT_OTHER, "bóng rổ", "basketball"),
    entry("🎮", CAT_OTHER, "tay cầm chơi game, trò chơi", "video game, controller"),
    entry("📷", CAT_OTHER, "máy ảnh, chụp hình", "camera, photo"),
    entry("🎬", CAT_OTHER, "bảng quay phim, điện ảnh", "clapper board, movie"),
    entry("🎧", CAT_OTHER, "tai nghe, nghe nhạc", "headphone, audio"),
    entry("🎤", CAT_OTHER, "micro, hát karaoke, thu âm", "microphone, sing"),
    entry("🌍", CAT_OTHER, "trái đất, thế giới, toàn cầu", "globe, earth, world"),
];

pub fn strip_vietnamese_diacritics(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        for lower in ch.to_lowercase() {
            let mapped = match lower {
                'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
                | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' => 'a',
                'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' => 'e',
                'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' => 'i',
                'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
                | 'ớ' | 'ở' | 'ỡ' | 'ợ' => 'o',
                'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' => 'u',
                'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' => 'y',
                'đ' => 'd',
                other => other,
            };
            out.push(mapped);
        }
    }
    out
}

pub(crate) fn split_keyword_tokens(normalized: &str) -> Vec<&str> {
    normalized
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn search_emojis(query: &str) -> Vec<&'static EmojiEntry> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return EMOJI_CATALOG.iter().collect();
    }

    let norm_query = strip_vietnamese_diacritics(trimmed);
    let terms: Vec<&str> = norm_query.split_whitespace().collect();
    if terms.is_empty() {
        return EMOJI_CATALOG.iter().collect();
    }

    let joined_terms = terms.join(" ");

    let mut top_tier = Vec::new();
    let mut phrase_tier = Vec::new();
    let mut primary_tier = Vec::new();
    let mut exact_tier = Vec::new();
    let mut prefix_tier = Vec::new();
    let mut substring_tier = Vec::new();

    for item in EMOJI_CATALOG {
        if item.glyph.contains(trimmed) {
            top_tier.push(item);
            continue;
        }

        let norm_vi = strip_vietnamese_diacritics(item.keywords_vi);
        let norm_en = strip_vietnamese_diacritics(item.keywords_en);
        let norm_cat = strip_vietnamese_diacritics(item.category);

        let all_match_substring = terms.iter().all(|term| {
            norm_vi.contains(term) || norm_en.contains(term) || norm_cat.contains(term)
        });
        if !all_match_substring {
            continue;
        }

        let first_vi = norm_vi.split(',').next().unwrap_or("").trim();
        let first_en = norm_en.split(',').next().unwrap_or("").trim();
        if first_vi == joined_terms || first_en == joined_terms {
            top_tier.push(item);
            continue;
        }

        let has_exact_phrase = norm_vi
            .split(',')
            .chain(norm_en.split(','))
            .any(|phrase| phrase.trim() == joined_terms);
        if has_exact_phrase {
            phrase_tier.push(item);
            continue;
        }

        let primary_vi = split_keyword_tokens(first_vi);
        let primary_en = split_keyword_tokens(first_en);
        let all_primary = terms
            .iter()
            .all(|term| primary_vi.contains(term) || primary_en.contains(term));
        if all_primary {
            primary_tier.push(item);
            continue;
        }

        let vi_words = split_keyword_tokens(&norm_vi);
        let en_words = split_keyword_tokens(&norm_en);
        let all_exact = terms
            .iter()
            .all(|term| vi_words.contains(term) || en_words.contains(term));
        if all_exact {
            exact_tier.push(item);
            continue;
        }

        let all_prefix = terms.iter().all(|term| {
            vi_words.iter().any(|w| w.starts_with(term))
                || en_words.iter().any(|w| w.starts_with(term))
        });
        if all_prefix {
            prefix_tier.push(item);
        } else {
            substring_tier.push(item);
        }
    }

    top_tier.extend(phrase_tier);
    top_tier.extend(primary_tier);
    top_tier.extend(exact_tier);
    top_tier.extend(prefix_tier);
    top_tier.extend(substring_tier);
    top_tier
}

pub const ZALO_EMOTICONS: &[(&str, &str)] = &[
    (":-))", "🤣"),
    (":-((", "😭"),
    (":-)", "😊"),
    (":-D", "😄"),
    (":-(", "😞"),
    (";-)", "😉"),
    (":-P", "😛"),
    (":-O", "😮"),
    (":-o", "😮"),
    (":-*", "😘"),
    ("B-)", "😎"),
    ("b-)", "😎"),
    (":')", "😂"),
    (":'(", "😢"),
    (":))", "🤣"),
    (":((", "😭"),
    (":)", "😊"),
    (":D", "😄"),
    (":(", "😞"),
    (";)", "😉"),
    (":P", "😛"),
    (":p", "😛"),
    (":O", "😮"),
    (":o", "😮"),
    (":*", "😘"),
    (":>", "😆"),
    ("^_^", "😊"),
    (">_<", "😣"),
    ("<3", "❤️"),
    ("_()_", "🙏"),
    ("8-)", "🤓"),
    ("/-heart", "❤️"),
    ("/-strong", "👍"),
    ("/-weak", "👎"),
    ("/-ok", "👌"),
    ("/-rose", "🌹"),
    ("/-thanks", "🙏"),
    ("/-beer", "🍻"),
    ("/-cake", "🎂"),
    ("/-bd", "🎂"),
    ("/-share", "💌"),
    ("/-coffee", "☕"),
    ("/-bye", "👋"),
    ("/-no", "🙅"),
    ("/-punish", "😤"),
    ("/-wipe", "😓"),
    ("/-fade", "🥀"),
    ("/-v", "✌️"),
    ("/-punch", "👊"),
    ("/-hug", "🤗"),
    ("/-cry", "😭"),
    ("/-clap", "👏"),
    ("/-break", "💔"),
    ("/-shit", "💩"),
    ("/-li", "☀️"),
    ("/-bome", "💣"),
    ("/-bad", "👎"),
    ("/-loveu", "🥰"),
];

fn lookup_emoticon(token: &str) -> Option<&'static str> {
    ZALO_EMOTICONS
        .iter()
        .find_map(|&(code, emoji)| (code == token).then_some(emoji))
}

fn looks_like_url_or_email(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    if lower.contains("://")
        || lower.starts_with("http:")
        || lower.starts_with("https:")
        || lower.starts_with("ftp:")
        || lower.starts_with("www.")
        || lower.starts_with("mailto:")
    {
        return true;
    }
    if let Some((local, domain)) = lower.split_once('@')
        && !local.is_empty()
        && domain.contains('.')
    {
        return true;
    }
    false
}

fn is_outer_quote_or_punct(ch: char) -> bool {
    matches!(
        ch,
        ',' | '.' | '!' | '?' | ';' | '"' | '\'' | '…' | ']' | '}' | '[' | '{'
    )
}

fn replace_token(token: &str) -> String {
    if looks_like_url_or_email(token) {
        return token.to_string();
    }
    if let Some(emoji) = lookup_emoticon(token) {
        return emoji.to_string();
    }

    let mut start = 0;
    let mut end = token.len();

    while start < end {
        let rest = &token[start..end];
        let Some(first) = rest.chars().next() else {
            break;
        };
        if matches!(first, '"' | '\'' | '[' | '{' | '(') {
            if let Some(emoji) = lookup_emoticon(rest) {
                return format!("{}{}", &token[..start], emoji);
            }
            start += first.len_utf8();
        } else {
            break;
        }
    }

    while start < end {
        let core = &token[start..end];
        if let Some(emoji) = lookup_emoticon(core) {
            return format!("{}{}{}", &token[..start], emoji, &token[end..]);
        }
        let Some(last) = core.chars().next_back() else {
            break;
        };
        if is_outer_quote_or_punct(last) {
            end -= last.len_utf8();
        } else {
            break;
        }
    }

    token.to_string()
}

pub fn replace_zalo_emoticons(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut idx = 0;

    while idx < text.len() {
        let rest = &text[idx..];
        let Some(ch) = rest.chars().next() else {
            break;
        };
        if ch.is_whitespace() {
            let ws_len = rest
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(rest.len());
            out.push_str(&rest[..ws_len]);
            idx += ws_len;
        } else {
            let tok_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let token = &rest[..tok_len];
            out.push_str(&replace_token(token));
            idx += tok_len;
        }
    }

    out
}

fn choose_sprite_grid(img_w: u32, img_h: u32, total_frames: u32) -> Option<(u32, u32)> {
    let max_cols = total_frames.min(img_w);
    let mut best_exact: Option<(f64, u32, u32)> = None;

    for cols in 1..=max_cols {
        let rows = total_frames.div_ceil(cols);
        if rows > img_h || !img_w.is_multiple_of(cols) || !img_h.is_multiple_of(rows) {
            continue;
        }
        let fw = img_w / cols;
        let fh = img_h / rows;
        let aspect_err = ((fw as f64) / (fh as f64)).ln().abs();
        let waste = (cols * rows - total_frames) as f64;
        let dir_penalty =
            if (img_w > img_h && cols < rows) || (img_h > img_w && rows < cols) {
                0.001
            } else {
                0.0
            };
        let score = aspect_err * 10.0 + waste * 0.25 + dir_penalty;
        if best_exact
            .as_ref()
            .is_none_or(|(best_score, _, _)| score < *best_score)
        {
            best_exact = Some((score, cols, rows));
        }
    }

    if let Some((_, cols, rows)) = best_exact {
        return Some((cols, rows));
    }

    let mut best_padded: Option<(f64, u32, u32)> = None;
    for cols in 1..=max_cols {
        let rows = total_frames.div_ceil(cols) + 1;
        if rows > img_h || !img_w.is_multiple_of(cols) || !img_h.is_multiple_of(rows) {
            continue;
        }
        let fw = img_w / cols;
        let fh = img_h / rows;
        let aspect_err = ((fw as f64) / (fh as f64)).ln().abs();
        let waste = (cols * rows - total_frames) as f64;
        let score = aspect_err * 10.0 + waste * 0.25;
        if best_padded
            .as_ref()
            .is_none_or(|(best_score, _, _)| score < *best_score)
        {
            best_padded = Some((score, cols, rows));
        }
    }

    if let Some((_, cols, rows)) = best_padded {
        return Some((cols, rows));
    }

    let mut best_approx: Option<(f64, u32, u32)> = None;
    for cols in 1..=max_cols {
        let rows = total_frames.div_ceil(cols);
        if rows > img_h {
            continue;
        }
        let fw = img_w / cols;
        let fh = img_h / rows;
        if fw == 0 || fh == 0 {
            continue;
        }
        let aspect_err = ((fw as f64) / (fh as f64)).ln().abs();
        let waste = (cols * rows - total_frames) as f64;
        let score = aspect_err * 10.0 + waste * 0.25;
        if best_approx
            .as_ref()
            .is_none_or(|(best_score, _, _)| score < *best_score)
        {
            best_approx = Some((score, cols, rows));
        }
    }

    best_approx.map(|(_, cols, rows)| (cols, rows))
}

pub fn slice_sprite_sheet_frames(
    rgba: &[u8],
    img_w: u32,
    img_h: u32,
    total_frames: u32,
    duration_ms: u32,
) -> Option<Vec<(ColorImage, u32)>> {
    if total_frames <= 1 || img_w == 0 || img_h == 0 {
        return None;
    }
    let max_cells = img_w.saturating_mul(img_h);
    if total_frames > max_cells {
        return None;
    }
    let expected_len = (img_w as usize).checked_mul(img_h as usize)?.checked_mul(4)?;
    if rgba.len() != expected_len {
        return None;
    }

    let (cols, rows) = choose_sprite_grid(img_w, img_h, total_frames)?;
    let frame_w = img_w / cols;
    let frame_h = img_h / rows;
    if frame_w == 0 || frame_h == 0 {
        return None;
    }

    let base_delay_ms =
        (duration_ms.max(total_frames.saturating_mul(40)) / total_frames).clamp(25, 400);
    let img_stride = (img_w as usize) * 4;
    let frame_stride = (frame_w as usize) * 4;
    let frame_bytes = frame_stride.checked_mul(frame_h as usize)?;

    let max_frames_by_bytes = (crate::state::MAX_ANIMATION_RGBA_BYTES / frame_bytes).max(1);
    let max_allowed_frames = crate::state::MAX_ANIMATION_FRAMES.min(max_frames_by_bytes);
    let keep_count = (total_frames as usize).min(max_allowed_frames).max(1);
    let frame_delay_ms = if keep_count < total_frames as usize {
        let keep_u64 = keep_count as u64;
        let total_loop_ms = u64::from(base_delay_ms).saturating_mul(u64::from(total_frames));
        ((total_loop_ms + keep_u64 / 2) / keep_u64).clamp(25, u64::from(u32::MAX)) as u32
    } else {
        base_delay_ms
    };

    let mut frames = Vec::with_capacity(keep_count);
    for out_idx in 0..keep_count {
        let idx = if keep_count == total_frames as usize {
            out_idx as u32
        } else {
            (((out_idx as u64) * u64::from(total_frames)) / (keep_count as u64)) as u32
        };
        let col = idx % cols;
        let row = idx / cols;
        let x_offset = (col as usize) * frame_stride;
        let y_start = (row as usize) * (frame_h as usize);

        let mut frame_rgba = vec![0u8; frame_bytes];
        for dy in 0..(frame_h as usize) {
            let src_start = (y_start + dy) * img_stride + x_offset;
            let dst_start = dy * frame_stride;
            frame_rgba[dst_start..dst_start + frame_stride]
                .copy_from_slice(&rgba[src_start..src_start + frame_stride]);
        }

        let image = ColorImage::from_rgba_unmultiplied(
            [frame_w as usize, frame_h as usize],
            &frame_rgba,
        );
        frames.push((image, frame_delay_ms));
    }

    Some(frames)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn catalog_has_over_220_unique_emojis_in_valid_categories() {
        assert!(
            EMOJI_CATALOG.len() >= 220,
            "expected >= 220 emojis, got {}",
            EMOJI_CATALOG.len()
        );
        let allowed_cats: HashSet<&str> = EMOJI_CATEGORY_ORDER.iter().copied().collect();
        let mut seen_glyphs = HashSet::new();
        for entry in EMOJI_CATALOG {
            assert!(
                allowed_cats.contains(entry.category),
                "unexpected category {}",
                entry.category
            );
            assert!(
                seen_glyphs.insert(entry.glyph),
                "duplicate emoji glyph {}",
                entry.glyph
            );
            assert!(!entry.keywords_vi.trim().is_empty());
            assert!(!entry.keywords_en.trim().is_empty());
        }
    }

    #[test]
    fn strip_diacritics_handles_precomposed_and_decomposed_vietnamese() {
        assert_eq!(strip_vietnamese_diacritics("Cười Đùa Ăn Uống"), "cuoi dua an uong");
        assert_eq!(strip_vietnamese_diacritics("Trái tim"), "trai tim");
        assert_eq!(strip_vietnamese_diacritics("cu\u{031b}o\u{0300}i"), "cuoi");
    }

    #[test]
    fn search_emojis_matches_vietnamese_without_diacritics_and_english() {
        assert_eq!(search_emojis("").len(), EMOJI_CATALOG.len());

        let cuoi_plain = search_emojis("cuoi");
        let cuoi_vi = search_emojis("cười");
        assert!(!cuoi_plain.is_empty());
        assert_eq!(
            cuoi_plain.iter().map(|e| e.glyph).collect::<Vec<_>>(),
            cuoi_vi.iter().map(|e| e.glyph).collect::<Vec<_>>()
        );
        assert!(cuoi_plain.iter().any(|e| e.glyph == "😄"));

        let smile = search_emojis("smile");
        assert!(smile.iter().any(|e| e.glyph == "😊"));

        let heart = search_emojis("trai tim");
        assert!(!heart.is_empty());
        assert_eq!(heart[0].glyph, "❤️");

        let tim = search_emojis("tim");
        assert!(tim.iter().take(12).any(|e| e.glyph == "❤️"));
    }

    #[test]
    fn replace_zalo_emoticons_replaces_tokens_and_preserves_urls() {
        assert_eq!(
            replace_zalo_emoticons("Chào bạn :) hôm nay vui :D nhé!"),
            "Chào bạn 😊 hôm nay vui 😄 nhé!"
        );
        assert_eq!(
            replace_zalo_emoticons("Cảm ơn /-thanks, gửi /-heart /-strong!"),
            "Cảm ơn 🙏, gửi ❤️ 👍!"
        );
        assert_eq!(
            replace_zalo_emoticons(":-) :( :-( ;) :P :O :'( :* B-) ^_^ >_< <3"),
            "😊 😞 😞 😉 😛 😮 😢 😘 😎 😊 😣 ❤️"
        );
        assert_eq!(
            replace_zalo_emoticons("/-ok /-rose /-beer /-cake /-share /-coffee /-bye /-no /-punish /-wipe /-fade /-v /-punch /-hug /-cry /-clap"),
            "👌 🌹 🍻 🎂 💌 ☕ 👋 🙅 😤 😓 🥀 ✌️ 👊 🤗 😭 👏"
        );
        assert_eq!(
            replace_zalo_emoticons("Link https://chat.zalo.me/:)/test?a=:( và http://localhost:8080/a:D nha :)"),
            "Link https://chat.zalo.me/:)/test?a=:( và http://localhost:8080/a:D nha 😊"
        );
        assert_eq!(
            replace_zalo_emoticons("Họp lúc 10:30 tại mail@example.com :/path"),
            "Họp lúc 10:30 tại mail@example.com :/path"
        );
        assert_eq!(
            replace_zalo_emoticons("Dòng 1 :))\nDòng 2 :-(( https://zalo.me/pc"),
            "Dòng 1 🤣\nDòng 2 😭 https://zalo.me/pc"
        );
    }

    fn build_colored_grid_rgba(
        cols: u32,
        rows: u32,
        frame_w: u32,
        frame_h: u32,
    ) -> (u32, u32, Vec<u8>) {
        let img_w = cols * frame_w;
        let img_h = rows * frame_h;
        let mut rgba = vec![0u8; (img_w * img_h * 4) as usize];
        for r in 0..rows {
            for c in 0..cols {
                let idx = (r * cols + c) as u8;
                let color = [
                    idx.wrapping_mul(20).wrapping_add(10),
                    (r as u8).wrapping_mul(40),
                    (c as u8).wrapping_mul(40),
                    255,
                ];
                for dy in 0..frame_h {
                    for dx in 0..frame_w {
                        let x = c * frame_w + dx;
                        let y = r * frame_h + dy;
                        let off = ((y * img_w + x) * 4) as usize;
                        rgba[off..off + 4].copy_from_slice(&color);
                    }
                }
            }
        }
        (img_w, img_h, rgba)
    }

    #[test]
    fn slice_sprite_sheet_handles_horizontal_1d_vertical_1d_and_2d_grids() {
        // Horizontal 1D strip: 4 frames of 8x8 -> 32x8
        let (hw, hh, h_rgba) = build_colored_grid_rgba(4, 1, 8, 8);
        let h_frames = slice_sprite_sheet_frames(&h_rgba, hw, hh, 4, 400).expect("1d horiz");
        assert_eq!(h_frames.len(), 4);
        for (i, (img, delay)) in h_frames.iter().enumerate() {
            assert_eq!(img.size, [8, 8]);
            assert_eq!(*delay, 100);
            assert_eq!(img.pixels[0].r(), (i as u8) * 20 + 10);
        }

        // Vertical 1D strip: 5 frames of 6x6 -> 6x30
        let (vw, vh, v_rgba) = build_colored_grid_rgba(1, 5, 6, 6);
        let v_frames = slice_sprite_sheet_frames(&v_rgba, vw, vh, 5, 100).expect("1d vert");
        assert_eq!(v_frames.len(), 5);
        for (i, (img, delay)) in v_frames.iter().enumerate() {
            assert_eq!(img.size, [6, 6]);
            assert_eq!(*delay, 40);
            assert_eq!(img.pixels[0].r(), (i as u8) * 20 + 10);
        }

        // 2D grid with trailing empty cells: 4x3 grid of 10x10 (10 active frames)
        let (gw, gh, g_rgba) = build_colored_grid_rgba(4, 3, 10, 10);
        let g_frames = slice_sprite_sheet_frames(&g_rgba, gw, gh, 10, 6000).expect("2d grid");
        assert_eq!(g_frames.len(), 10);
        for (i, (img, delay)) in g_frames.iter().enumerate() {
            assert_eq!(img.size, [10, 10]);
            assert_eq!(*delay, 400);
            assert_eq!(img.pixels[0].r(), (i as u8) * 20 + 10);
        }

        // Invalid inputs return None cleanly
        assert!(slice_sprite_sheet_frames(&h_rgba, hw, hh, 1, 200).is_none());
        assert!(slice_sprite_sheet_frames(&h_rgba, 0, hh, 4, 200).is_none());
        assert!(slice_sprite_sheet_frames(&[0u8; 16], hw, hh, 4, 200).is_none());
    }

    #[test]
    fn slice_sprite_sheet_bounds_frame_count_and_rgba_bytes_with_proportional_delay() {
        // 80 frames (10x8 of 8x8) -> capped at MAX_ANIMATION_FRAMES (60) with loop duration preserved.
        let (w80, h80, rgba80) = build_colored_grid_rgba(10, 8, 8, 8);
        let frames80 = slice_sprite_sheet_frames(&rgba80, w80, h80, 80, 4000).expect("80 frames");
        assert!(frames80.len() <= crate::state::MAX_ANIMATION_FRAMES);
        assert_eq!(frames80.len(), crate::state::MAX_ANIMATION_FRAMES);
        assert_eq!(frames80[0].0.pixels[0].r(), 10);
        let total_bytes_80: usize = frames80.iter().map(|(img, _)| img.pixels.len() * 4).sum();
        assert!(total_bytes_80 <= crate::state::MAX_ANIMATION_RGBA_BYTES);
        let total_dur_80: u64 = frames80.iter().map(|(_, d)| u64::from(*d)).sum();
        assert!((3800..=4200).contains(&total_dur_80));

        // 16 frames of 400x400 (10.24 MiB total > 6 MiB) -> capped to <= 6 MiB RGBA bytes.
        let (wb, hb, rgbab) = build_colored_grid_rgba(4, 4, 400, 400);
        let frames_big = slice_sprite_sheet_frames(&rgbab, wb, hb, 16, 1600).expect("byte cap");
        assert!(frames_big.len() < 16);
        assert!(frames_big.len() <= crate::state::MAX_ANIMATION_FRAMES);
        let total_bytes_big: usize = frames_big.iter().map(|(img, _)| img.pixels.len() * 4).sum();
        assert!(total_bytes_big <= crate::state::MAX_ANIMATION_RGBA_BYTES);
        let total_dur_big: u64 = frames_big.iter().map(|(_, d)| u64::from(*d)).sum();
        assert!((1500..=1700).contains(&total_dur_big));
    }
}
