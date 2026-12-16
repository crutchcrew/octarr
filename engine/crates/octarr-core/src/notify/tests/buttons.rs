use proptest::prelude::*;

use super::*;

/// What `event` goes out as, through a notifier that has heard nothing yet.
async fn first_message(event: &Event) -> Result<Notification, Box<dyn std::error::Error>> {
	let notifier = notifier(Recorder::default())?;

	let outcome = notifier.notify(event, NOW).await;

	assert_eq!(outcome, Outcome::Sent);
	notifier
		.transport()
		.sent()
		.pop()
		.ok_or_else(|| "nothing was sent".into())
}

fn taps(notification: &Notification) -> Vec<&Button> {
	notification
		.buttons()
		.iter()
		.filter(|button| button.acts())
		.collect()
}

#[tokio::test]
async fn gives_a_decision_that_destroys_nothing_a_signed_button_per_answer() -> TestResult {
	let decision = decision("d-7", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	let event = asking("i-7", decision)?;

	let message = first_message(&event).await?;
	let buttons = message.buttons();

	assert_eq!(buttons.len(), 3);
	assert_eq!(buttons[0].kind(), ButtonKind::View);
	assert_eq!(buttons[0].label(), "Open");
	assert_eq!(buttons[0].url(), "https://octarr.example/decisions/d-7");
	assert_eq!(buttons[1].label(), "Answer 0");
	assert_eq!(buttons[2].label(), "Answer 1");

	for (button, choice) in buttons[1..].iter().zip(["choice-0", "choice-1"]) {
		let token = button
			.url()
			.strip_prefix("https://octarr.example/decisions/d-7/tap/")
			.ok_or("a tap link points under the decision's page")?;
		let tap = verify(&key()?, "d-7", token, NOW + 60)?;

		assert!(button.acts());
		assert_eq!(tap.choice, choice);
		assert_eq!(tap.expires_at, NOW + 72 * HOUR);
	}

	Ok(())
}

#[tokio::test]
async fn gives_a_decision_that_needs_the_owner_no_button_that_acts() -> TestResult {
	let decision = decision("d-8", ActionClass::A3, &[Effect::Changes, Effect::Keeps])?;
	let event = asking("i-8", decision)?;

	let message = first_message(&event).await?;

	assert_eq!(message.buttons().len(), 1);
	assert_eq!(message.buttons()[0].kind(), ButtonKind::View);
	assert_eq!(
		message.buttons()[0].url(),
		"https://octarr.example/decisions/d-8"
	);
	Ok(())
}

#[tokio::test]
async fn gives_a_decision_with_a_destructive_answer_no_button_that_acts() -> TestResult {
	for effect in [Effect::Deletes, Effect::Replaces] {
		let decision = decision("d-9", ActionClass::A1, &[effect, Effect::Keeps])?;
		let event = asking("i-9", decision)?;

		let message = first_message(&event).await?;

		assert_eq!(taps(&message).len(), 0, "{effect:?}");
		assert_eq!(message.buttons().len(), 1, "{effect:?}");
		assert_eq!(message.click(), "https://octarr.example/decisions/d-9");
	}

	Ok(())
}

#[tokio::test]
async fn fits_three_answers_under_the_page_button_by_keeping_the_first_two() -> TestResult {
	let decision = decision(
		"d-3",
		ActionClass::A2,
		&[Effect::Changes, Effect::Changes, Effect::Keeps],
	)?;
	let event = asking("i-3", decision)?;

	let message = first_message(&event).await?;

	assert_eq!(message.buttons().len(), BUTTONS_MAX);
	assert_eq!(taps(&message).len(), 2);
	assert_eq!(message.buttons()[2].label(), "Answer 1");
	Ok(())
}

#[tokio::test]
async fn puts_no_session_key_or_secret_in_a_tap_link() -> TestResult {
	let secret = "0123456789abcdef0123456789abcdef";
	let notifier = Notifier::new(
		Recorder::default(),
		settings()?,
		TapKey::derive(&crate::config::Secret::new(secret.to_owned()))?,
		Redactor::new([secret]),
	)?;
	let decision = decision("d-4", ActionClass::A1, &[Effect::Changes, Effect::Keeps])?;
	let event = asking("i-4", decision)?;

	notifier.notify(&event, NOW).await;
	let sent = notifier.transport().sent();

	for button in sent.iter().flat_map(Notification::buttons) {
		let url = button.url();

		assert!(
			url.starts_with("https://octarr.example/decisions/d-4"),
			"{url}"
		);
		assert!(!url.contains('?'), "{url}");
		assert!(!url.contains(secret), "{url}");
		assert!(!url.to_ascii_lowercase().contains("session"), "{url}");
	}

	Ok(())
}

#[test]
fn makes_no_one_tap_for_a_decision_it_may_not_have() -> TestResult {
	let a3 = decision("d-1", ActionClass::A3, &[Effect::Keeps, Effect::Changes])?;
	let deleting = decision("d-2", ActionClass::A1, &[Effect::Keeps, Effect::Deletes])?;
	let safe = decision("d-3", ActionClass::A2, &[Effect::Changes, Effect::Keeps])?;

	let counts = [&a3, &deleting, &safe].map(|decision| decision.one_tap().len());

	assert_eq!(counts, [0, 0, 2]);
	Ok(())
}

#[test]
fn refuses_a_decision_without_two_or_three_distinct_answers() -> TestResult {
	let one = decision("d-1", ActionClass::A1, &[Effect::Keeps]);
	let four = decision("d-1", ActionClass::A1, &[Effect::Keeps; 4]);
	let twice = Decision::new(
		"d-1",
		ActionClass::A1,
		vec![
			Choice::new("same", "One", Effect::Keeps)?,
			Choice::new("same", "Two", Effect::Changes)?,
		],
	);

	assert!(one.is_err());
	assert!(four.is_err());
	assert!(twice.is_err());
	Ok(())
}

fn any_class() -> impl Strategy<Value = ActionClass> {
	prop::sample::select(vec![
		ActionClass::A0,
		ActionClass::A1,
		ActionClass::A2,
		ActionClass::A3,
	])
}

fn any_effect() -> impl Strategy<Value = Effect> {
	prop::sample::select(vec![
		Effect::Keeps,
		Effect::Changes,
		Effect::Deletes,
		Effect::Replaces,
	])
}

proptest! {
	#[test]
	fn a_button_acts_only_under_a_decision_that_destroys_nothing_and_is_not_a3(
		class in any_class(),
		effects in prop::collection::vec(any_effect(), 2..=3),
		reminder in prop::option::of(prop::sample::select(vec![Reminder::Day, Reminder::ThreeDays])),
	) {
		let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
		let decision = decision("d-p", class, &effects)?;
		let destructive =
			class == ActionClass::A3 || effects.iter().any(|effect| effect.is_destructive());
		let mut event = asking("i-p", decision)?;

		if let Some(reminder) = reminder {
			event.signal = Signal::Reminder(reminder);
		}

		let message = runtime
			.block_on(first_message(&event))
			.map_err(|error| TestCaseError::fail(error.to_string()))?;
		let acting = taps(&message);

		prop_assert!(message.buttons().len() <= BUTTONS_MAX);
		prop_assert!(!message.buttons().is_empty());
		prop_assert!(!message.buttons()[0].acts());

		if destructive {
			prop_assert_eq!(acting.len(), 0);
			prop_assert_eq!(message.buttons().len(), 1);
		} else {
			prop_assert_eq!(acting.len(), effects.len().min(BUTTONS_MAX - 1));
		}
	}
}

#[tokio::test]
async fn links_no_decision_whose_id_or_answers_the_redactor_would_touch() -> TestResult {
	let secret = "Sup3rSecretValue";
	let notifier = Notifier::new(
		Recorder::default(),
		settings()?,
		key()?,
		Redactor::new([secret]),
	)?;
	let leaky_id = Decision::new(
		"d-Sup3rSecretValue",
		ActionClass::A1,
		vec![
			Choice::new("grab", "Grab", Effect::Changes)?,
			Choice::new("wait", "Wait", Effect::Keeps)?,
		],
	)?;
	let leaky_choice = Decision::new(
		"d-ok",
		ActionClass::A1,
		vec![
			Choice::new("sup3rsecretvalue", "Grab", Effect::Changes)?,
			Choice::new("wait", "Wait", Effect::Keeps)?,
		],
	)?;

	let outcomes = [
		notifier.notify(&asking("i-1", leaky_id)?, NOW).await,
		notifier.notify(&asking("i-2", leaky_choice)?, NOW).await,
	];
	let sent = notifier.transport().sent();

	assert_eq!(outcomes, [Outcome::Sent; 2]);
	assert_eq!(sent[0].click(), "https://octarr.example/decisions");
	assert_eq!(sent[0].buttons().len(), 1);
	assert_eq!(
		sent[0].buttons()[0].url(),
		"https://octarr.example/decisions"
	);
	// The answer whose id would leak gets no button; the other still does
	assert_eq!(taps(&sent[1]).len(), 1);
	assert_eq!(taps(&sent[1])[0].label(), "Wait");

	for message in &sent {
		for text in message.texts() {
			assert!(!text.to_lowercase().contains("sup3rsecretvalue"), "{text}");
		}
	}

	Ok(())
}

#[test]
fn prints_no_id_label_or_text_of_a_decision_or_an_event() -> TestResult {
	let decision = Decision::new(
		"d-private-name",
		ActionClass::A1,
		vec![
			Choice::new("grab-private", "Grab the private thing", Effect::Changes)?,
			Choice::new("wait", "Wait", Effect::Keeps)?,
		],
	)?;
	let mut event = asking("incident-private", decision.clone())?;
	event.body = "private body".to_owned();
	let tap = *decision
		.one_tap()
		.first()
		.ok_or("an answer a button may give")?;
	let mut settings = settings()?;
	settings.base_url = BaseUrl::parse("https://private.example/octarr")?;
	let notifier = Notifier::new(Recorder::default(), settings, key()?, Redactor::default())?;

	let printed = [
		format!("{decision:?}"),
		format!("{event:?}"),
		format!("{tap:?}"),
		format!("{notifier:?}"),
	];

	for text in &printed {
		assert!(!text.contains("private"), "{text}");
		assert!(!text.contains("Grab"), "{text}");
	}

	Ok(())
}
