use copybox_core::sensitive::{id_card_valid, inspect_and_mask, luhn_valid};

#[test]
fn mask_api_key_and_jwt() {
    let api = inspect_and_mask("token sk-proj-abcdef1234567890 end");
    assert!(api.is_sensitive);
    assert_eq!(api.badge_key, "MaskTagApiKey");
    assert!(!api.masked_text.contains("abcdef1234567890"));
    assert!(api.masked_text.contains("••••"));

    let jwt = inspect_and_mask(
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
    );
    assert!(jwt.is_sensitive);
    assert_eq!(jwt.badge_key, "MaskTagApiKey");
    assert!(!jwt.masked_text.contains("dozjgNryP4J3jVmNHl0w5N"));
}

#[test]
fn mask_quoted_password_and_url_credentials() {
    let pwd = inspect_and_mask(r#"password = "SuperSecret123""#);
    assert!(pwd.is_sensitive);
    assert_eq!(pwd.badge_key, "MaskTagPassword");
    assert!(!pwd.masked_text.contains("SuperSecret123"));
    assert!(pwd.masked_text.contains('"'), "quotes are preserved");
    assert!(pwd.masked_text.contains("S••••••3"));

    let url = inspect_and_mask("https://alice:hunter2@example.com/private");
    assert!(url.is_sensitive);
    assert_eq!(url.badge_key, "MaskTagPassword");
    assert!(!url.masked_text.contains("hunter2"));
    assert!(url.masked_text.contains("https://alice:"));
    assert!(url.masked_text.contains("@example.com"));
}

#[test]
fn mask_private_key_block_masks_whole_block() {
    let key = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA1234567890\npassword: insideSecret\n-----END RSA PRIVATE KEY-----";
    let result = inspect_and_mask(key);
    assert!(result.is_sensitive);
    assert_eq!(result.badge_key, "MaskTagSecret");
    assert!(!result.masked_text.contains("MIIEowIBAAKCAQEA"));
    assert!(!result.masked_text.contains("insideSecret"));
    assert!(result.masked_text.contains("BEGIN PRIVATE KEY"));
}

#[test]
fn validates_id_cards_and_bank_cards() {
    assert!(id_card_valid("11010519491231002X"));
    assert!(!id_card_valid("110105194912310021"));
    assert!(luhn_valid("4111111111111111"));
    assert!(!luhn_valid("4111111111111112"));

    let id = inspect_and_mask("身份证 11010519491231002X");
    assert!(id.is_sensitive);
    assert_eq!(id.badge_key, "MaskTagIdCard");
    assert!(id.masked_text.contains("110105••••••••002X"));

    let bank = inspect_and_mask("卡号 4111 1111 1111 1111");
    assert!(bank.is_sensitive);
    assert_eq!(bank.badge_key, "MaskTagBankCard");
    assert!(bank.masked_text.contains("4111 •••• •••• 1111"));

    let invalid_bank = inspect_and_mask("卡号 4111 1111 1111 1112");
    assert!(
        !invalid_bank.is_sensitive,
        "Luhn-invalid numbers are ignored"
    );
}

#[test]
fn masks_phone_with_digit_boundaries() {
    let phone = inspect_and_mask("联系 13812345678 即可");
    assert!(phone.is_sensitive);
    assert_eq!(phone.badge_key, "MaskTagPhone");
    assert!(phone.masked_text.contains("138••••5678"));

    let embedded = inspect_and_mask("编号 99138123456780 结束");
    assert!(
        !embedded.is_sensitive,
        "digits embedded in a longer run are not phones"
    );
}

#[test]
fn overlapping_spans_are_merged_with_highest_priority() {
    let mixed =
        inspect_and_mask("证件 11010519491231002X 与卡 4111 1111 1111 1111 以及 13812345678");
    assert!(mixed.is_sensitive);
    assert_eq!(mixed.spans.len(), 3, "three non-overlapping spans");
    assert_eq!(mixed.badge_key, "MaskTagIdCard");
    assert!(mixed.masked_text.contains("110105••••••••002X"));
    assert!(mixed.masked_text.contains("4111 •••• •••• 1111"));
    assert!(mixed.masked_text.contains("138••••5678"));
    assert!(!mixed.masked_text.contains("11010519491231002X"));
}

#[test]
fn benign_text_is_untouched() {
    for text in ["", "   ", "100% complete", "hello world", "version 4.1.0"] {
        let result = inspect_and_mask(text);
        assert!(!result.is_sensitive, "must not flag: {text}");
        assert_eq!(result.masked_text, text);
    }
}
