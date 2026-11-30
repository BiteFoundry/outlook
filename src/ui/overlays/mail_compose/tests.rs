use super::*;
use crate::{config::DraftStore, models::EmailRecipient};

fn sample_contacts() -> Vec<ContactItem> {
    vec![
        ContactItem {
            id: "c1".into(),
            display_name: "Alice Smith".into(),
            given_name: Some("Alice".into()),
            surname: Some("Smith".into()),
            email_addresses: vec!["alice@contoso.com".into()],
            mobile_phone: None,
            business_phones: vec![],
            company_name: Some("Contoso".into()),
            job_title: None,
            department: None,
            notes: None,
            source: "contact".into(),
        },
        ContactItem {
            id: "c2".into(),
            display_name: "Bob Jones".into(),
            given_name: Some("Bob".into()),
            surname: Some("Jones".into()),
            email_addresses: vec!["bob@contoso.com".into()],
            mobile_phone: None,
            business_phones: vec![],
            company_name: None,
            job_title: None,
            department: None,
            notes: None,
            source: "directory".into(),
        },
    ]
}

#[test]
fn recipient_autocomplete_matches_and_inserts_chip() {
    let mut compose = MailComposeOverlay::new();
    compose.to = "al".to_string();
    compose.field = 0;
    let contacts = sample_contacts();
    let matches = compose.matching_contacts(&contacts);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].1, "alice@contoso.com");

    compose.apply_contact_suggestion(matches[0].1);
    assert_eq!(compose.to, "alice@contoso.com, ");
    assert_eq!(compose.parsed_to(), vec!["alice@contoso.com"]);

    // Second recipient after comma
    compose.to.push_str("bob");
    let matches2 = compose.matching_contacts(&contacts);
    assert_eq!(matches2.len(), 1);
    assert_eq!(matches2[0].1, "bob@contoso.com");
    compose.apply_contact_suggestion(matches2[0].1);
    assert_eq!(
        compose.parsed_to(),
        vec!["alice@contoso.com", "bob@contoso.com"]
    );
}

#[test]
fn reply_and_draft_stash_roundtrip() {
    let mail = MailMessage {
        id: "msg-42".into(),
        internet_message_id: None,
        conversation_id: Some("conv-42".into()),
        folder_id: Some("inbox".into()),
        subject: "Budget Q4".into(),
        from: Some(EmailRecipient {
            name: Some("Alice".into()),
            address: "alice@contoso.com".into(),
        }),
        to_recipients: vec![EmailRecipient {
            name: Some("Me".into()),
            address: "me@contoso.com".into(),
        }],
        cc_recipients: vec![EmailRecipient {
            name: Some("Carol".into()),
            address: "carol@contoso.com".into(),
        }],
        bcc_recipients: vec![],
        reply_to: vec![],
        received_at: "2026-11-19T00:00:00Z".into(),
        sent_at: None,
        last_modified_at: None,
        is_read: true,
        is_draft: false,
        flagged: false,
        importance: "normal".into(),
        inference_classification: None,
        has_attachments: false,
        body_loaded: true,
        preview: "Please review".into(),
        body_html: "<p>Please review</p>".into(),
        body_plain: "Please review".into(),
        attachments: vec![],
        meeting_request: None,
        web_link: None,
        ..Default::default()
    };

    let mut compose = MailComposeOverlay::reply(&mail, true, "me@contoso.com");
    assert_eq!(compose.subject, "Re: Budget Q4");
    assert_eq!(compose.parsed_to(), vec!["alice@contoso.com"]);
    assert_eq!(compose.parsed_cc(), vec!["carol@contoso.com"]);

    compose.body.insert_str("Looks good to me!");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drafts.json");
    let mut store = DraftStore::default();
    store.set_mail(compose.mode.draft_key(), compose.to_draft_entry());
    store.save_to(&path).unwrap();

    let loaded = DraftStore::load_from(&path).unwrap();
    let entry = loaded.get_mail(&compose.mode.draft_key()).unwrap();
    let restored = MailComposeOverlay::from_draft_entry(compose.mode.clone(), entry);
    assert_eq!(restored.body.text(), "Looks good to me!");
    assert_eq!(restored.subject, "Re: Budget Q4");
}

#[tokio::test]
async fn handle_ctrl_enter_submits_mail_and_esc_stashes() {
    let mut compose = MailComposeOverlay::new();
    compose.to = "alice@contoso.com".into();
    compose.subject = "Hello".into();
    compose.field = 4;
    compose.body.insert_str("Body text");

    let esc_outcome = compose.handle(&Action::CloseOverlay, &[]);
    assert!(matches!(
        esc_outcome,
        OverlayOutcome::CloseAndDispatch(Action::StashMailDraft(_))
    ));

    let send_outcome = compose.handle(&Action::OverlaySubmit, &[]);
    assert!(matches!(
        send_outcome,
        OverlayOutcome::Dispatch(Action::SubmitMailCompose)
    ));
}
