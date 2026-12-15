//! The message that goes out, and how an event becomes one.
//!
//! A [`Notification`] can only be made here, from an event or from the digest, so every one
//! that reaches a transport has been through the redactor, the length caps and the rule on
//! buttons. [`Notification::discloses`] checks all of that again on the finished message.

use std::fmt::{self, Write as _};

use sha2::{Digest as _, Sha256};

use super::event::{AnswerPage, Category, Decision, Event, OneTap, Reminder, Signal};
use super::link::{self, ANSWER_PAGE, BaseUrl, DECISIONS_PAGE, TapKey, is_page_token};
use super::redact::{HIDDEN, MASK, Redactor, link_shows_media, strip_media};

/// The longest title, in bytes.
pub const TITLE_MAX: usize = 120;

/// The longest body of a message of its own, in bytes.
pub const BODY_MAX: usize = 1_000;

/// The longest body of a digest, in bytes. ntfy keeps 4096 as text and makes a longer one a
/// file, so a digest stays well under that.
pub const DIGEST_BODY_MAX: usize = 3_800;

/// The longest label on a button, in bytes.
pub const LABEL_MAX: usize = 40;

/// The most buttons ntfy shows under one message.
pub const BUTTONS_MAX: usize = 3;

/// Every tag a message may carry: the ones [`Category::tag`] gives, and the digest's.
const TAGS: &[&str] = &[
	"question",
	"rotating_light",
	"warning",
	"lock",
	"white_check_mark",
	"hourglass",
	"grey_question",
	"construction",
	"memo",
];

/// What a text cut short ends with.
const ELLIPSIS: char = '…';

/// How often a text is scrubbed and cut again before it is taken as settled.
const SETTLE_ROUNDS: usize = 3;

/// How loud a message is, as ntfy's five levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
	/// Hidden until looked for.
	Min,
	/// No sound.
	Low,
	/// The usual sound.
	Default,
	/// A long sound.
	High,
	/// Breaks through "do not disturb".
	Max,
}

impl Priority {
	/// ntfy's number for the level, 1 to 5.
	#[must_use]
	pub const fn level(self) -> u8 {
		match self {
			Self::Min => 1,
			Self::Low => 2,
			Self::Default => 3,
			Self::High => 4,
			Self::Max => 5,
		}
	}
}

/// What a button does when tapped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ButtonKind {
	/// Opens an octarr page.
	View,
	/// Answers a decision with a `POST` to a signed one-tap link.
	Tap,
}

/// A button under a message. Only the notifier makes one, and a [`ButtonKind::Tap`] only out
/// of a [`OneTap`]:
///
/// ```compile_fail,E0451
/// # use octarr_core::notify::{Button, ButtonKind};
/// let forged = Button { kind: ButtonKind::Tap, label: String::new(), url: String::new() };
/// ```
///
/// Nor can anything outside sign a link:
///
/// ```compile_fail,E0425
/// let token = octarr_core::notify::sign;
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Button {
	kind: ButtonKind,
	label: String,
	url: String,
}

impl Button {
	fn view(label: &str, url: String) -> Self {
		Self {
			kind: ButtonKind::View,
			label: label.to_owned(),
			url,
		}
	}

	#[must_use]
	pub const fn kind(&self) -> ButtonKind {
		self.kind
	}

	#[must_use]
	pub fn label(&self) -> &str {
		&self.label
	}

	#[must_use]
	pub fn url(&self) -> &str {
		&self.url
	}

	/// Whether tapping it acts, rather than opens a page.
	#[must_use]
	pub fn acts(&self) -> bool {
		self.kind == ButtonKind::Tap
	}
}

/// Prints the kind of button only: a label names what the message is about.
impl fmt::Debug for Button {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		fmt::Debug::fmt(&self.kind, f)
	}
}

/// A message ready for a transport.
#[derive(Clone, PartialEq, Eq)]
pub struct Notification {
	title: String,
	body: String,
	priority: Priority,
	tags: Vec<String>,
	click: String,
	sequence_id: String,
	buttons: Vec<Button>,
	/// Whether the event behind it may carry a button that acts. The notifier refuses to send
	/// a message that has one when this is false, as a second lock behind [`OneTap`].
	taps_allowed: bool,
}

impl Notification {
	#[must_use]
	pub fn title(&self) -> &str {
		&self.title
	}

	#[must_use]
	pub fn body(&self) -> &str {
		&self.body
	}

	#[must_use]
	pub const fn priority(&self) -> Priority {
		self.priority
	}

	#[must_use]
	pub fn tags(&self) -> &[String] {
		&self.tags
	}

	/// The page that opens when the message is tapped.
	#[must_use]
	pub fn click(&self) -> &str {
		&self.click
	}

	/// The name later messages about the same incident replace this one by, on ntfy and on the
	/// phone. Letters, digits and dashes, at most 64.
	#[must_use]
	pub fn sequence_id(&self) -> &str {
		&self.sequence_id
	}

	#[must_use]
	pub fn buttons(&self) -> &[Button] {
		&self.buttons
	}

	/// Whether the message keeps its own rules: no button that acts under an event that may
	/// not have one, three buttons at most, and every text within its cap.
	#[must_use]
	pub fn is_sound(&self) -> bool {
		(self.taps_allowed || !self.buttons.iter().any(Button::acts))
			&& self.buttons.len() <= BUTTONS_MAX
			&& self.title.len() <= TITLE_MAX
			&& self.body.len() <= DIGEST_BODY_MAX
			&& self
				.buttons
				.iter()
				.all(|button| button.label().len() <= LABEL_MAX)
	}

	/// Whether the finished message would give away anything: it is not sound, a text in it is
	/// not as [`settle`] leaves it, a tag is not one octarr gives, or a link discloses
	/// ([`link_discloses`]). Checked on every message just ahead of the transport.
	#[must_use]
	pub fn discloses(&self, redactor: &Redactor, base: &BaseUrl) -> bool {
		let texts = [self.title.as_str(), self.body.as_str()]
			.into_iter()
			.chain(self.buttons.iter().map(Button::label));

		!self.is_sound()
			|| !is_sequence_id(&self.sequence_id)
			|| self.tags.iter().any(|tag| !TAGS.contains(&tag.as_str()))
			|| texts
				.into_iter()
				.any(|text| redactor.scrub(text) != text || strip_media(text) != text)
			|| link_discloses(redactor, base, &self.click, false)
			|| self.buttons.iter().any(|button| {
				link_discloses(
					redactor,
					base,
					button.url(),
					button.kind() == ButtonKind::Tap,
				)
			})
	}

	/// Every text in the message, for the tests that nothing leaks.
	#[must_use]
	pub fn texts(&self) -> Vec<&str> {
		let mut texts = vec![
			self.title.as_str(),
			self.body.as_str(),
			self.click.as_str(),
			self.sequence_id.as_str(),
		];
		texts.extend(self.tags.iter().map(String::as_str));
		texts.extend(
			self.buttons
				.iter()
				.flat_map(|button| [button.label(), button.url()]),
		);
		texts
	}
}

/// Prints the shape and none of the text.
impl fmt::Debug for Notification {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Notification")
			.field("priority", &self.priority)
			.field("tags", &self.tags.len())
			.field("buttons", &self.buttons)
			.finish_non_exhaustive()
	}
}

/// `text` cut to at most `max` bytes on a character boundary, ending in an ellipsis when cut,
/// with control characters other than newlines made spaces.
#[must_use]
pub fn cap(text: &str, max: usize) -> String {
	let clean: String = text
		.trim()
		.chars()
		.map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
		.collect();

	if clean.len() <= max {
		return clean;
	}

	let room = max.saturating_sub(ELLIPSIS.len_utf8());
	let mut end = room;

	while end > 0 && !clean.is_char_boundary(end) {
		end -= 1;
	}

	let mut cut = clean[..end].trim_end().to_owned();
	cut.push(ELLIPSIS);
	cut
}

/// `text` scrubbed, stripped of paths, file names and release names, and cut to `max` bytes,
/// again until none of those changes it, so what is sent is what they would leave as it is. A
/// text that will not settle is withheld.
#[must_use]
pub fn settle(redactor: &Redactor, text: &str, max: usize) -> String {
	let once = |text: &str| cap(&strip_media(&redactor.scrub(text)), max);
	let mut settled = once(text);

	for _ in 0..SETTLE_ROUNDS {
		let again = once(&settled);

		if again == settled {
			return settled;
		}

		settled = again;
	}

	MASK.to_owned()
}

/// The sequence id of an incident: a hash of its key, so the key itself never leaves.
#[must_use]
pub fn sequence_id(incident: &str) -> String {
	hash_id("octarr-", incident)
}

/// `prefix` and the first 12 bytes of the SHA-256 of `text`, in hex.
fn hash_id(prefix: &str, text: &str) -> String {
	let hash = Sha256::digest(text.as_bytes());

	hash[..12]
		.iter()
		.fold(String::from(prefix), |mut id, byte| {
			// Writing to a String cannot fail
			let _ = write!(id, "{byte:02x}");
			id
		})
}

/// Whether `id` is one this module makes: a fixed prefix, then letters, digits and dashes.
fn is_sequence_id(id: &str) -> bool {
	id.starts_with("octarr-")
		&& id.len() <= 64
		&& id
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Whether `link` would give anything away: it points anywhere but under `base`, or the part
/// after the base does.
///
/// octarr's own routes are known by their shape, and only what fills them in is checked: the
/// home page and the list of decisions have nothing to check, a decision's page its id, and a
/// one-tap link its decision's id and its token, which must show no configured value either. A
/// one-tap route, or anything else under the decisions, is taken only in those shapes, and a
/// one-tap route only from a button that acts (`tap`). Any other part after the base is an
/// app's page, and all of it, path, query and fragment, must show no credential, no configured
/// value and no file or release name, as written or percent-decoded.
pub(super) fn link_discloses(redactor: &Redactor, base: &BaseUrl, link: &str, tap: bool) -> bool {
	let Some(rest) = link
		.strip_prefix(base.as_str())
		.and_then(|rest| rest.strip_prefix('/'))
	else {
		return true;
	};
	let decisions = DECISIONS_PAGE.trim_start_matches('/');
	let parts: Vec<&str> = rest.split('/').collect();

	match parts.as_slice() {
		[decisions_part, id, "tap", token] if tap && *decisions_part == decisions => {
			!linkable(redactor, id) || !is_token(token) || redactor.leaks(token)
		}
		// A button that acts goes nowhere but its one-tap route
		_ if tap => true,
		[""] => false,
		[decisions_part] if *decisions_part == decisions => false,
		// The page that confirms an answer, its token whole and showing no configured value
		[decisions_part, page] if *decisions_part == decisions && answer_token(page).is_some() => {
			answer_token(page).is_none_or(|token| !is_page_token(token) || redactor.leaks(token))
		}
		[decisions_part, id] if *decisions_part == decisions => !linkable(redactor, id),
		// Nothing else under the decisions, a one-tap route least of all, is a page to open
		[decisions_part, ..] if *decisions_part == decisions => true,
		_ => !redactor.is_clean(rest) || link_shows_media(rest),
	}
}

/// Whether `token` has the shape of a one-tap token: unpadded URL-safe base64, of a length a
/// signed link can have.
fn is_token(token: &str) -> bool {
	(1..=512).contains(&token.len())
		&& token
			.bytes()
			.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// What the formatter needs besides the event.
pub(super) struct Context<'a> {
	pub base: &'a BaseUrl,
	pub key: &'a TapKey,
	pub redactor: &'a Redactor,
	pub now: i64,
	pub tap_lifetime: i64,
}

/// How loud an event of its own is.
const fn priority(event: &Event) -> Priority {
	match (event.signal, event.category) {
		(Signal::Escalated { .. }, _) | (_, Category::SafeMode) => Priority::Max,
		(_, Category::Escalation | Category::Outage | Category::Decision) => Priority::High,
		(Signal::Reminder(_), _) => Priority::Default,
		_ => Priority::Low,
	}
}

/// What goes before the title for a step up or a reminder.
fn prefix(signal: Signal) -> String {
	match signal {
		Signal::Escalated { level } => format!("Escalated (level {level}): "),
		Signal::Reminder(Reminder::Day) => "Still open after a day: ".to_owned(),
		Signal::Reminder(Reminder::ThreeDays) => "Still open after three days: ".to_owned(),
		Signal::Opened | Signal::Resolved => String::new(),
	}
}

/// Whether `id` may go into a link: the redactor would leave it as it is, and it names no file
/// or release.
fn linkable(redactor: &Redactor, id: &str) -> bool {
	link::is_id(id) && redactor.is_clean(id) && !link_shows_media(id)
}

/// Whether a settled text was withheld whole, so it says nothing.
fn withheld(text: &str) -> bool {
	text == HIDDEN || text == MASK
}

/// The title of `event` as the owner may read it, settled. A title withheld whole gives way to
/// the name of its category, which says what happened without what it happened to.
pub(super) fn title_of(redactor: &Redactor, event: &Event) -> String {
	let title = settle(redactor, &event.title, TITLE_MAX);

	if withheld(&title) {
		settle(redactor, event.category.heading().1, TITLE_MAX)
	} else {
		title
	}
}

/// The body that stands in for one withheld whole.
const BODY_WITHHELD: &str = "The details are on the octarr pages.";

/// The message of its own for `event`.
pub(super) fn immediate(event: &Event, context: &Context<'_>) -> Notification {
	let redactor = context.redactor;
	let title = settle(
		redactor,
		&format!("{}{}", prefix(event.signal), title_of(redactor, event)),
		TITLE_MAX,
	);
	let body = match settle(redactor, &event.body, BODY_MAX) {
		body if withheld(&body) => settle(redactor, BODY_WITHHELD, BODY_MAX),
		body => body,
	};
	let home = context.base.page("/");
	let click = match (&event.decision, &event.page) {
		// Answered on pages of its own: the inbox is where it stands
		(Some(decision), _) if decision.pages().is_some() => context.base.decisions(),
		(Some(decision), _) if linkable(redactor, decision.id()) => {
			context.base.decision(decision.id())
		}
		(Some(_), _) => context.base.decisions(),
		// An app's page goes in only as the last check would pass it
		(None, Some(page)) => {
			let link = context.base.page(page);

			if link_discloses(redactor, context.base, &link, false) {
				home
			} else {
				link
			}
		}
		(None, None) => home,
	};
	let (buttons, taps_allowed) = event
		.decision
		.as_ref()
		.map_or((Vec::new(), false), |decision| buttons(decision, context));

	Notification {
		title,
		body,
		priority: priority(event),
		tags: vec![event.category.tag().to_owned()],
		click,
		sequence_id: sequence_id(event.incident.as_str()),
		buttons,
		taps_allowed,
	}
}

/// The buttons under a decision: one that opens its page, then a signed button for each answer
/// [`Decision::one_tap`] allows, as many as fit. A decision that allows none, or whose id the
/// redactor would touch, gets the page only.
fn buttons(decision: &Decision, context: &Context<'_>) -> (Vec<Button>, bool) {
	// Settled like any label: a short configured value can be part of it too
	let open = settle(context.redactor, "Open", LABEL_MAX);

	if let Some(pages) = decision.pages() {
		return (answer_buttons(decision, pages, &open, context), false);
	}

	if !linkable(context.redactor, decision.id()) {
		return (vec![Button::view(&open, context.base.decisions())], false);
	}

	let mut buttons = vec![Button::view(&open, context.base.decision(decision.id()))];
	let taps = decision.one_tap();
	let allowed = !taps.is_empty();

	for tap in taps
		.into_iter()
		.filter(|tap| linkable(context.redactor, tap.choice().id()))
		.take(BUTTONS_MAX - 1)
	{
		match tap_button(tap, context) {
			Some(button) => buttons.push(button),
			// Without a sound link no answer is offered: the page still takes it
			None => return (buttons.into_iter().take(1).collect(), allowed),
		}
	}

	(buttons, allowed)
}

/// The buttons under a decision answered on pages of its own: one that opens the inbox, then one
/// per answer [`Decision::one_tap`] allows that has a page, as many as fit. Each opens the page
/// where the owner, signed in, confirms the answer: none of them acts by itself, and a decision
/// that may not be answered with one tap gets the inbox only, whatever pages it names.
fn answer_buttons(
	decision: &Decision,
	pages: &[AnswerPage],
	open: &str,
	context: &Context<'_>,
) -> Vec<Button> {
	let mut buttons = vec![Button::view(open, context.base.decisions())];

	for tap in decision.one_tap() {
		if buttons.len() >= BUTTONS_MAX {
			break;
		}

		let page = pages
			.iter()
			.find(|page| page.choice() == tap.choice().id())
			.filter(|page| !context.redactor.leaks(page.token()));

		if let Some(url) = page.and_then(|page| context.base.answer(page.token())) {
			let label = settle(context.redactor, tap.choice().label(), LABEL_MAX);
			buttons.push(Button::view(&label, url));
		}
	}

	buttons
}

/// The token in an answer page's address, the part under the decisions: `one-tap?token=…`.
fn answer_token(page: &str) -> Option<&str> {
	let name = ANSWER_PAGE.rsplit('/').next()?;

	page.strip_prefix(name)?.strip_prefix("?token=")
}

/// The signed button for one answer.
///
/// A token is random, so it can spell a short configured value by chance. One that does is
/// drawn again with a new nonce, a few times, and then the answer is left to the page.
fn tap_button(tap: OneTap<'_>, context: &Context<'_>) -> Option<Button> {
	let expires_at = context.now.saturating_add(context.tap_lifetime);

	for _ in 0..TOKEN_DRAWS {
		let nonce = link::nonce().ok()?;
		let token = link::sign(context.key, tap, context.now, expires_at, nonce).ok()?;

		if context.redactor.leaks(&token) {
			continue;
		}

		return Some(Button {
			kind: ButtonKind::Tap,
			label: settle(context.redactor, tap.choice().label(), LABEL_MAX),
			url: context.base.tap(tap.decision().id(), &token)?,
		});
	}

	None
}

/// How many tokens are drawn for one button before it is left out.
const TOKEN_DRAWS: usize = 16;

/// One line of the digest.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Line {
	pub incident: String,
	pub category: Category,
	/// Already scrubbed and cut to [`TITLE_MAX`].
	pub text: String,
	/// Whether it stands in for a message the flood cap held back.
	pub held: bool,
	/// When it was queued, in Unix seconds.
	pub queued_at: i64,
}

/// Prints the category only: the line names what the owner watches.
impl fmt::Debug for Line {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Line")
			.field("category", &self.category)
			.field("held", &self.held)
			.finish_non_exhaustive()
	}
}

/// The digest for `lines`, of which `dropped` more did not fit in memory, sent as `name`, the
/// `number`th digest, due at `slot`.
pub(super) fn digest(
	lines: &[Line],
	dropped: usize,
	name: &str,
	slot: i64,
	number: u64,
	context: &Context<'_>,
) -> Notification {
	let mut ordered: Vec<&Line> = lines.iter().collect();
	ordered.sort_by_key(|line| line.category.heading().0);

	let total = lines.len() + dropped;
	let noun = if total == 1 { "update" } else { "updates" };
	// Settled like any title: a short configured value can be part of it too
	let title = settle(
		context.redactor,
		&format!("{name}: {total} {noun}"),
		TITLE_MAX,
	);
	let mut body = String::new();
	let mut heading = None;
	let mut shown = 0;

	for line in &ordered {
		let (order, text) = line.category.heading();
		let mut chunk = String::new();

		if heading != Some(order) {
			if !body.is_empty() {
				chunk.push('\n');
			}

			chunk.push_str(text);
			chunk.push('\n');
		}

		chunk.push_str("• ");
		chunk.push_str(&settle(context.redactor, &line.text, TITLE_MAX));
		chunk.push('\n');

		// Room is kept for the closing line that counts what did not fit
		if body.len() + chunk.len() + 40 > DIGEST_BODY_MAX {
			break;
		}

		body.push_str(&chunk);
		heading = Some(order);
		shown += 1;
	}

	if shown < total {
		// Writing to a String cannot fail
		let _ = writeln!(body, "…and {} more on the octarr pages", total - shown);
	}

	Notification {
		title,
		body: settle(context.redactor, &body, DIGEST_BODY_MAX),
		priority: Priority::Low,
		tags: vec!["memo".to_owned()],
		click: context.base.page("/"),
		sequence_id: hash_id("octarr-digest-", &format!("{slot}-{number}")),
		buttons: Vec::new(),
		taps_allowed: false,
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn message(buttons: Vec<Button>, taps_allowed: bool) -> Notification {
		Notification {
			title: "Title".to_owned(),
			body: "Body".to_owned(),
			priority: Priority::High,
			tags: Vec::new(),
			click: "https://octarr.example/".to_owned(),
			sequence_id: sequence_id("incident"),
			buttons,
			taps_allowed,
		}
	}

	fn tap() -> Button {
		Button {
			kind: ButtonKind::Tap,
			label: "Delete".to_owned(),
			url: "https://octarr.example/decisions/d/tap/x".to_owned(),
		}
	}

	fn view() -> Button {
		Button::view("Open", "https://octarr.example/decisions/d".to_owned())
	}

	#[test]
	fn finds_a_button_that_acts_unsound_where_the_event_may_not_have_one() {
		let smuggled = message(vec![view(), tap()], false);
		let allowed = message(vec![view(), tap()], true);
		let page_only = message(vec![view()], false);
		let too_many = message(vec![view(), view(), view(), view()], false);

		assert!(!smuggled.is_sound());
		assert!(allowed.is_sound());
		assert!(page_only.is_sound());
		assert!(!too_many.is_sound());
	}

	#[test]
	fn finds_what_a_finished_message_would_give_away() -> Result<(), super::super::NotifyError> {
		let base = BaseUrl::parse("https://octarr.example")?;
		let redactor = Redactor::new(["s3cret-value"]);
		let fine = message(vec![view()], false);
		let mut in_title = message(Vec::new(), false);
		in_title.title = "key S3CRET-VALUE".to_owned();
		let mut in_label = message(vec![view()], false);
		in_label.buttons[0].label = "Bearer abc123def456".to_owned();
		let mut in_link = message(Vec::new(), false);
		in_link.click = "https://octarr.example/x?k=s3cret%2Dvalue".to_owned();
		let mut elsewhere = message(Vec::new(), false);
		elsewhere.click = "https://octarr.example.evil/".to_owned();
		let mut in_tag = message(Vec::new(), false);
		in_tag.tags = vec!["apikey=1".to_owned()];
		let mut bad_sequence = message(Vec::new(), false);
		bad_sequence.sequence_id = "s3cret-value".to_owned();

		let found = [
			&in_title,
			&in_label,
			&in_link,
			&elsewhere,
			&in_tag,
			&bad_sequence,
		]
		.map(|message| message.discloses(&redactor, &base));

		assert!(!fine.discloses(&redactor, &base));
		assert_eq!(found, [true; 6]);
		Ok(())
	}

	#[test]
	fn finds_a_file_release_name_or_foreign_tag_in_a_finished_message()
	-> Result<(), super::super::NotifyError> {
		let base = BaseUrl::parse("https://octarr.example")?;
		let redactor = Redactor::default();
		let mut file_in_title = message(Vec::new(), false);
		file_in_title.title = "Stuck: episode.mkv".to_owned();
		let mut release_in_body = message(Vec::new(), false);
		release_in_body.body = "Show.Name.S01E02.1080p.WEB-DL.x264-GROUP".to_owned();
		let mut path_in_body = message(Vec::new(), false);
		path_in_body.body = "Failed at /data/media/tv".to_owned();
		let mut file_in_link = message(Vec::new(), false);
		file_in_link.click = "https://octarr.example/healer/Show.Name.S01E02.mkv".to_owned();
		let mut foreign_tag = message(Vec::new(), false);
		foreign_tag.tags = vec!["skull".to_owned()];

		let found = [
			&file_in_title,
			&release_in_body,
			&path_in_body,
			&file_in_link,
			&foreign_tag,
		]
		.map(|message| message.discloses(&redactor, &base));

		assert_eq!(found, [true; 5]);
		Ok(())
	}

	#[test]
	fn settles_file_and_release_names_and_paths_out_of_a_text() {
		let redactor = Redactor::default();

		let settled = settle(
			&redactor,
			"Movie.Title.2019.2160p.mkv at /srv/films/x stalled; see release notes.",
			200,
		);

		assert_eq!(settled, "[hidden] at [hidden] stalled; see release notes.");
	}

	#[test]
	fn checks_only_what_fills_octarr_s_own_routes() -> Result<(), super::super::NotifyError> {
		let base = BaseUrl::parse("https://octarr.example")?;
		let redactor = Redactor::new(["dec", "s3cret-value"]);
		let mut decision = message(vec![view()], false);
		decision.click = "https://octarr.example/decisions/d-1".to_owned();
		decision.buttons[0].url = "https://octarr.example/decisions".to_owned();
		let mut tapped = message(vec![tap()], true);
		tapped.buttons[0].url =
			"https://octarr.example/decisions/d-1/tap/dec-s3cret-value".to_owned();
		let mut token_in_click = message(Vec::new(), false);
		token_in_click.click = "https://octarr.example/decisions/d-1/tap/s3cret-value".to_owned();
		let mut tap_elsewhere = message(vec![tap()], true);
		tap_elsewhere.buttons[0].url = "https://octarr.example/items".to_owned();
		let mut secret_id = message(Vec::new(), false);
		secret_id.click = "https://octarr.example/decisions/s3cret-value".to_owned();

		let mut tap_in_view = message(vec![view()], false);
		tap_in_view.buttons[0].url = "https://octarr.example/decisions/d-1/tap/x".to_owned();
		let mut under_decisions = message(Vec::new(), false);
		under_decisions.click = "https://octarr.example/decisions/d-1/x".to_owned();

		let found = [
			&tapped,
			&token_in_click,
			&tap_elsewhere,
			&secret_id,
			&tap_in_view,
			&under_decisions,
		]
		.map(|message| message.discloses(&redactor, &base));
		let clean =
			[&decision, &tap_in_view].map(|message| message.discloses(&Redactor::default(), &base));

		assert!(!decision.discloses(&redactor, &base));
		assert_eq!(found, [true; 6]);
		assert_eq!(clean, [false, true]);
		Ok(())
	}

	#[test]
	fn finds_a_name_only_decoding_or_its_spacing_shows() -> Result<(), super::super::NotifyError> {
		let base = BaseUrl::parse("https://octarr.example")?;
		let redactor = Redactor::default();
		let mut encoded_query = message(Vec::new(), false);
		encoded_query.click = "https://octarr.example/items?file=Sample%20Film%2Emkv".to_owned();
		let mut encoded_twice = message(Vec::new(), false);
		encoded_twice.click = "https://octarr.example/items#Sample%2520Film%252Emkv".to_owned();
		let mut spaced = message(Vec::new(), false);
		spaced.body = "Sample Film 2025 1080p WEB-DL".to_owned();
		let mut marked = message(Vec::new(), false);
		marked.title = "[hidden]Sample.mkv".to_owned();

		let found = [&encoded_query, &encoded_twice, &spaced, &marked]
			.map(|message| message.discloses(&redactor, &base));

		assert_eq!(found, [true; 4]);
		Ok(())
	}

	#[test]
	fn settles_a_text_the_redactor_then_leaves_alone() {
		let redactor = Redactor::new(["hunter2"]);
		let texts = [
			"Authorization: Bearer abcdefgh12345678 and more text to cut here",
			"password=hunter2 and a long tail",
			"plain",
		];

		let settled = texts.map(|text| settle(&redactor, text, 30));

		for text in &settled {
			assert!(redactor.is_clean(text), "{text}");
			assert!(text.len() <= 30, "{text}");
		}
	}

	#[test]
	fn cuts_on_a_character_boundary_and_blanks_control_characters() {
		let cut = cap("ééééé", 7);
		let cleaned = cap("a\u{7}b\nc", 100);

		assert_eq!(cut, "éé…");
		assert_eq!(cleaned, "a b\nc");
	}

	#[test]
	fn prints_no_text_of_a_message() {
		let printed = format!("{:?}", message(vec![tap()], false));

		assert!(!printed.contains("Title"));
		assert!(!printed.contains("Delete"));
		assert!(!printed.contains("octarr.example"));
	}
}
