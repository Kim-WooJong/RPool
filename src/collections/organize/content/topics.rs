//! Fixed local lexical rules over already verified bytes. Markup, links,
//! commands and instructions are inert data and never followed. Only a
//! constant label from `RULES` can leave this module; no excerpt or score.
use zeroize::Zeroizing;

/// A category needs a subject noun plus independent structural evidence.
pub(super) struct Rule {
    /// The only value that may leave the classifier.
    pub(super) label: &'static str,
    /// Subject nouns. Subjects of two different rules make a text ambiguous.
    subject: &'static [&'static str],
    /// Structure or activity terms, disjoint from the subject terms.
    detail: &'static [&'static str],
}

/// Fixed, concise Korean vocabulary, independent of the GUI language and filename.
pub(super) const RULES: &[Rule] = &[
    Rule {
        label: "회의록",
        subject: &["회의", "미팅", "meeting", "meetings", "standup"],
        detail: &[
            "안건", "의제", "참석", "결정", "논의", "후속", "agenda", "attendees", "minutes",
            "decisions", "action",
        ],
    },
    Rule {
        label: "연구자료",
        subject: &["연구", "실험", "논문", "research", "experiment", "experiments", "thesis"],
        detail: &[
            "가설", "방법론", "결과", "분석", "초록", "참고문헌", "hypothesis", "methods",
            "methodology", "results", "abstract", "references",
        ],
    },
    Rule {
        label: "여행계획",
        subject: &["여행", "관광", "trip", "travel", "itinerary", "vacation"],
        detail: &[
            "일정", "숙소", "항공", "출발", "도착", "호텔", "hotel", "flight", "flights",
            "departure", "arrival", "lodging",
        ],
    },
    Rule {
        label: "요리법",
        subject: &["레시피", "요리", "조리법", "recipe", "recipes", "cooking"],
        detail: &[
            "재료", "양념", "오븐", "볶", "끓", "ingredients", "oven", "bake", "simmer",
            "tablespoon", "teaspoon",
        ],
    },
    Rule {
        label: "개발문서",
        subject: &["소프트웨어", "개발", "코드", "software", "programming", "compiler"],
        detail: &[
            "빌드", "테스트", "배포", "디버깅", "버그", "build", "tests", "testing", "deployment",
            "debugging", "bug", "release",
        ],
    },
];

/// Distinctive markers matched after removing spaces and punctuation, so
/// `API_KEY`, `private-key` or spaced Hangul are caught. Conservative triage,
/// not a guarantee of private-data detection.
const COMPACT: &[&str] = &[
    "password", "passwd", "passphrase", "secret", "credential", "apikey", "accesskey",
    "privatekey", "private", "token", "authorization", "bearer", "recoverycode", "seedphrase",
    "mnemonic", "confidential", "donotshare", "personaldata", "personalinfo", "socialsecurity",
    "passport", "creditcard", "bankaccount", "accountnumber", "routingnumber", "phonenumber",
    "emailaddress", "salary", "payroll", "medical", "diagnosis", "patient", "비밀번호", "비번",
    "암호", "인증", "개인키", "비밀", "보안", "토큰", "복구코드", "기밀", "대외비", "비공개",
    "개인정보", "주민번호", "주민등록", "여권", "신분증", "운전면허", "연락처", "전화번호",
    "주소", "계좌", "카드번호", "신용카드", "급여", "연봉", "의료", "진단", "환자", "진료",
];

/// Short markers that would match inside ordinary words; whole words only.
const WORDS: &[&str] = &["ssn", "pin", "otp", "iban", "cvv", "cvc", "pwd", "pw"];

/// Alphanumeric words. Never allocates.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// Restricted vocabulary in any case or spacing.
fn markers(text: &str) -> bool {
    let mut compact = Zeroizing::new(String::with_capacity(text.len()));
    for c in text.chars().filter(|c| c.is_alphanumeric()) {
        compact.push(c.to_ascii_lowercase());
    }
    COMPACT.iter().any(|&m| compact.contains(m))
        || words(text).any(|w| WORDS.iter().any(|m| w.eq_ignore_ascii_case(m)))
}

/// A logical path whose name already suggests restricted material.
pub(super) fn restricted_name(path: &str) -> bool {
    path.contains('@') || markers(path)
}

/// Identifiers, email-like strings, long opaque tokens or restricted words
/// anywhere in the document, including after a confident-looking heading.
pub(super) fn sensitive(text: &str) -> bool {
    let (mut digits, mut run) = (0usize, 0usize);
    for c in text.chars() {
        if c.is_ascii_digit() {
            digits += 1;
        } else if !matches!(c, ' ' | '-' | '.' | '(' | ')' | '+' | '/' | '\t') {
            digits = 0;
        }
        run = if c.is_ascii_alphanumeric() { run + 1 } else { 0 };
        if c == '@' || digits >= 9 || run >= 24 {
            return true;
        }
    }
    markers(text)
}

/// Ordinary English/Korean prose and common typographic punctuation only.
/// Excludes NUL, other controls, direction overrides, zero-width and an
/// embedded BOM, so disguised or binary content is held, not classified.
fn plain(c: char) -> bool {
    c.is_ascii_graphic()
        || matches!(c,
            ' ' | '\r' | '\n' | '\t' | '가'..='힣' | 'ㄱ'..='ㅣ' | '·' | '°' | '–' | '—'
            | '‘' | '’' | '“' | '”' | '•' | '…' | '※' | '「' | '」' | '『' | '』' | '、' | '。')
}

/// English terms match whole words; Korean terms also match compounds and particles.
fn evidence(text: &str, terms: &[&str]) -> bool {
    words(text).any(|w| {
        terms
            .iter()
            .any(|&t| w == t || (!t.is_ascii() && w.starts_with(t)))
    })
}

/// Called only on digest-verified bytes. Folds ASCII in place instead of
/// making a second copy. Accepts an optional UTF-8 BOM at byte zero only.
pub(super) fn classify(bytes: &mut [u8]) -> Option<&'static str> {
    if bytes.is_empty() || bytes.len() as u64 > super::MAX_FILE {
        return None;
    }
    let text = std::str::from_utf8_mut(bytes).ok()?;
    text.make_ascii_lowercase();
    let text: &str = text;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let head = text.trim_start();
    if !text.chars().all(plain)
        || ["%pdf-", "{\\rtf", "#!", "<!doctype", "<html", "<?xml", "<svg"]
            .iter()
            .any(|&h| head.starts_with(h))
        || sensitive(text)
    {
        return None;
    }
    let mut matched = RULES.iter().filter(|r| evidence(text, r.subject));
    let rule = matched.next()?;
    if matched.next().is_some() || !evidence(text, rule.detail) {
        return None;
    }
    Some(rule.label)
}
