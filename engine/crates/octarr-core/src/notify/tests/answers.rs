//! Decisions answered on pages of their own: the action kernel signs the links, and the notifier
//! offers them as pages to open, under its own one-tap rule.

use super::*;

/// A token shaped like the action kernel's: version, decision, choice, nonce and MAC.
const TOKEN: &str = "v1.d-1.choice-0.bm9uY2Utbm9uY2Utbm9u.bWFjLW1hYy1tYWMtbWFjLW1hYw";

/// What `event` goes out as, through a notifier that knows `secrets`.
async fn sent(event: &Event, secrets: &[&str]) -> Result<Notification, Box<dyn std::error::Error>> {
	let notifier = Notifier::new(
		Recorder::default(),
		settings()?,
		key()?,
		Redactor::new(secrets.iter().copied()),
	)?;

	let outcome = notifier.notify(event, NOW).await;

	assert_eq!(outcome, Outcome::Sent);
	notifier
		.transport()
		.sent()
		.pop()
		.ok_or_else(|| "nothing was sent".into())
}

fn pages(tokens: &[(&str, &str)]) -> Result<Vec<AnswerPage>, NotifyError> {
	tokens
		.iter()
		.map(|(choice, token)| AnswerPage::new(choice, token))
		.collect()
}

#[tokio::test]
async fn opens_the_page_of_each_answer_the_rule_allows_and_none_acts() -> TestResult {
	let decision =
		decision("d-1", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?.answered_on(pages(
			&[("choice-0", TOKEN), ("choice-1", "v1.d-1.choice-1.a.b")],
		)?);
	let event = asking("i-1", decision)?;

	let message = sent(&event, &[]).await?;
	let buttons = message.buttons();

	assert_eq!(message.click(), "https://octarr.example/decisions");
	assert_eq!(
		buttons
			.iter()
			.map(|button| (button.kind(), button.label(), button.url()))
			.collect::<Vec<_>>(),
		[
			(ButtonKind::View, "Open", "https://octarr.example/decisions"),
			(
				ButtonKind::View,
				"Answer 0",
				&*format!("https://octarr.example/decisions/one-tap?token={TOKEN}")
			),
			(
				ButtonKind::View,
				"Answer 1",
				"https://octarr.example/decisions/one-tap?token=v1.d-1.choice-1.a.b"
			),
		]
	);
	assert!(!message.discloses(&Redactor::default(), &BaseUrl::parse(BASE)?));
	Ok(())
}

#[tokio::test]
async fn offers_no_page_for_a_decision_that_needs_the_owner_or_destroys() -> TestResult {
	for (class, effect) in [
		(ActionClass::A3, Effect::Changes),
		(ActionClass::A1, Effect::Deletes),
		(ActionClass::A2, Effect::Replaces),
	] {
		let decision = decision("d-2", class, &[effect, Effect::Keeps])?
			.answered_on(pages(&[("choice-0", TOKEN), ("choice-1", TOKEN)])?);
		let event = asking("i-2", decision)?;

		let message = sent(&event, &[]).await?;

		assert_eq!(
			message
				.buttons()
				.iter()
				.map(Button::url)
				.collect::<Vec<_>>(),
			["https://octarr.example/decisions"]
		);
	}

	Ok(())
}

#[tokio::test]
async fn leaves_out_a_page_whose_token_shows_a_configured_value() -> TestResult {
	let decision = decision("d-3", ActionClass::A2, &[Effect::Changes, Effect::Keeps])?
		.answered_on(pages(&[
			("choice-0", "v1.d-3.choice-0.s3cretvalue.x"),
			("choice-1", TOKEN),
		])?);
	let event = asking("i-3", decision)?;

	let message = sent(&event, &["s3cretvalue"]).await?;

	assert_eq!(
		message
			.buttons()
			.iter()
			.map(Button::label)
			.collect::<Vec<_>>(),
		["Open", "Answer 1"]
	);
	assert!(
		message
			.texts()
			.iter()
			.all(|text| !text.contains("s3cretvalue"))
	);
	Ok(())
}

#[test]
fn takes_only_a_token_no_url_reads_as_more_than_a_query_value() {
	for token in ["", "a b", "a&b=c", "a#b", "a/b", "a%20b", &"x".repeat(513)] {
		assert_eq!(
			AnswerPage::new("approve", token).err(),
			Some(NotifyError::Invalid(
				"an answer page's token is 1 to 512 letters, digits, ., - and _"
			)),
			"{token:?}"
		);
	}

	assert!(AnswerPage::new("not an id", TOKEN).is_err());
	assert!(AnswerPage::new("approve", TOKEN).is_ok());
}

#[test]
fn the_last_check_refuses_an_answer_page_with_more_than_its_token() -> TestResult {
	let base = BaseUrl::parse(BASE)?;
	let redactor = Redactor::new(["s3cretvalue"]);

	assert!(!message::link_discloses(
		&redactor,
		&base,
		&format!("{BASE}/decisions/one-tap?token={TOKEN}"),
		false
	));

	for link in [
		format!("{BASE}/decisions/one-tap?token=a&b=c"),
		format!("{BASE}/decisions/one-tap?token=s3cretvalue"),
		format!("{BASE}/decisions/one-tap?other={TOKEN}"),
		format!("{BASE}/decisions/one-tap/more?token={TOKEN}"),
	] {
		assert!(
			message::link_discloses(&redactor, &base, &link, false),
			"{link}"
		);
	}

	// A button that acts never goes to the page
	assert!(message::link_discloses(
		&redactor,
		&base,
		&format!("{BASE}/decisions/one-tap?token={TOKEN}"),
		true
	));
	Ok(())
}
