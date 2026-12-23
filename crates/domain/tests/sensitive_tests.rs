use domain::sensitive::{
    id_card_valid, inspect_and_mask, inspect_and_mask_no_prefilter, luhn_valid,
};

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

#[test]
fn quoted_passwords_with_spaces_and_delimiters_and_empty_user_urls() {
    let double_q = inspect_and_mask(r#"password = "my pass, with; spaces""#);
    assert!(double_q.is_sensitive);
    assert!(!double_q.masked_text.contains("my pass"));
    assert!(!double_q.masked_text.contains("spaces"));
    assert!(double_q.masked_text.contains("\"m••••••s\""));

    let single_q = inspect_and_mask("pwd='secret, value; 42'");
    assert!(single_q.is_sensitive);
    assert!(!single_q.masked_text.contains("secret"));
    assert!(single_q.masked_text.contains("'s••••••2'"));

    let redis = inspect_and_mask("redis://:mysecretpass@127.0.0.1:6379/0");
    assert!(redis.is_sensitive);
    assert_eq!(redis.badge_key, "MaskTagPassword");
    assert!(!redis.masked_text.contains("mysecretpass"));
    assert!(redis.masked_text.contains("redis://:••••••••@127.0.0.1"));
}

#[test]
fn tokens_preserve_trailing_dash_underscore_and_respect_boundaries() {
    let api_dash = inspect_and_mask("key=sk-abcdefghijkl- done");
    assert!(api_dash.is_sensitive);
    assert!(!api_dash.masked_text.contains("abcdefghijkl-"));
    assert!(api_dash.masked_text.ends_with(" done"));

    let jwt_dash =
        inspect_and_mask("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig_part_123- next");
    assert!(jwt_dash.is_sensitive);
    assert!(!jwt_dash.masked_text.contains("sig_part_123-"));
    assert!(jwt_dash.masked_text.ends_with(" next"));

    let overlong_akia = inspect_and_mask("AKIA1234567890123456EXTRA");
    assert!(
        !overlong_akia.is_sensitive,
        "overlong AKIA prefix must not false-positive"
    );
}

#[test]
fn higher_priority_inner_span_preserves_and_masks_outer_prefix_and_suffix() {
    let nested = inspect_and_mask("password=abc-sk-12345678901234");
    assert!(nested.is_sensitive);
    assert_eq!(nested.badge_key, "MaskTagApiKey");
    assert!(!nested.masked_text.contains("abc-"));
    assert!(!nested.masked_text.contains("12345678901234"));
    assert!(nested.masked_text.starts_with("password=••••••"));
    assert_eq!(nested.spans.len(), 2);

    let nested_both = inspect_and_mask("password=abc-eyJaaaaaa.bbbbbb.cccccc!xyz");
    assert!(nested_both.is_sensitive);
    assert_eq!(nested_both.badge_key, "MaskTagApiKey");
    assert!(!nested_both.masked_text.contains("abc-"));
    assert!(!nested_both.masked_text.contains("!xyz"));
    assert!(!nested_both.masked_text.contains("bbbbbb"));
    assert_eq!(nested_both.spans.len(), 3);
}

#[test]
fn bank_card_ignores_newlines_and_phone_ignores_hex_and_uuids() {
    let multiline = inspect_and_mask("4111\n1111\n1111\n1111");
    assert!(
        !multiline.is_sensitive,
        "bank card must not match across newlines"
    );

    let sha = inspect_and_mask("sha256: e3b0c44298fc13812345678a49b");
    assert!(!sha.is_sensitive, "hex hash must not match phone");

    let uuid = inspect_and_mask("550e8400-13812345678a-41d4-a716");
    assert!(!uuid.is_sensitive, "UUID segment must not match phone");

    let cn_adj = inspect_and_mask("联系13812345678即可");
    assert!(cn_adj.is_sensitive);
    assert!(cn_adj.masked_text.contains("联系138••••5678即可"));
}

#[test]
fn high_confidence_credential_distinguishes_secrets_from_ordinary_pii() {
    let creds = [
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def456",
        "token: sk-proj1234567890abcdef",
        "aws=akia1234567890abcdef",
        "Authorization: BEARER AbCdEfGhIjKlMnOpQrStUvWxYz",
        "postgres://admin:supersecret@db.local:5432/app",
        "密钥：MySuperSecret99",
    ];
    for sample in creds {
        let res = inspect_and_mask(sample);
        assert!(res.is_sensitive, "expected sensitive: {sample}");
        assert!(
            res.is_high_confidence_credential,
            "expected high-confidence credential: {sample}"
        );
    }

    let pii = [
        "联系13812345678即可",
        "身份证 11010519491231002X",
        "card 4111 1111 1111 1111",
    ];
    for sample in pii {
        let res = inspect_and_mask(sample);
        assert!(res.is_sensitive, "expected sensitive PII: {sample}");
        assert!(
            !res.is_high_confidence_credential,
            "ordinary PII must not be flagged as high-confidence credential: {sample}"
        );
    }

    // 1 MiB clean text with no trigger characters must pass fast path cleanly.
    let clean = "hello world lorem ipsum dolor sit amet\n".repeat(27_000);
    let res = inspect_and_mask(&clean);
    assert!(!res.is_sensitive);
    assert!(!res.is_high_confidence_credential);
}

#[test]
fn prefilter_matches_unprefiltered_results_exactly_and_is_faster() {
    let slack_sample = format!(
        "slack={}b-{}-{}-{}",
        "xox", "123456789012", "1234567890123", "abcdef1234567890"
    );
    let corpus = [
        "",
        "   ",
        "plain benign text with no secrets",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA\n-----END OPENSSH PRIVATE KEY-----",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYBG...\n-----END PGP PRIVATE KEY BLOCK-----",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc123def456",
        "https://alice:hunter2@example.com/private",
        "password: mySuperSecretPassword",
        "password=mySuperSecretPassword",
        "密码：mySuperSecretPassword",
        "Authorization: Bearer AbCdEfGhIjKlMnOpQrStUvWxYz",
        "key=sk-proj-abcdef1234567890",
        "tok=ghp_1234567890abcdefghij1234567890",
        "pat=github_pat_11ABCDEFGH0123456789_abcdefghijkl",
        slack_sample.as_str(),
        "aws=AKIA1234567890ABCDEF",
        concat!("gcp=AIza", "SyAbCdEfGhIjKlMnOpQrStUvWxYz1234567"),
        "身份证 11010519491231002X 卡 4111 1111 1111 1111 手机 13812345678",
        "struct Foo { a: i32, b: String }",
    ];
    for sample in corpus {
        let fast = inspect_and_mask(sample);
        let slow = inspect_and_mask_no_prefilter(sample);
        assert_eq!(
            (
                fast.is_sensitive,
                fast.is_high_confidence_credential,
                fast.badge_key,
                fast.masked_text.as_str(),
            ),
            (
                slow.is_sensitive,
                slow.is_high_confidence_credential,
                slow.badge_key,
                slow.masked_text.as_str(),
            ),
            "prefilter mismatch on sample: {sample}"
        );
    }

    let clean = "hello world lorem ipsum dolor sit amet\n".repeat(27_000);
    let t0 = std::time::Instant::now();
    let fast = inspect_and_mask(&clean);
    let fast_elapsed = t0.elapsed();

    let t1 = std::time::Instant::now();
    let slow = inspect_and_mask_no_prefilter(&clean);
    let slow_elapsed = t1.elapsed();

    assert!(!fast.is_sensitive && !slow.is_sensitive);
    assert!(
        fast_elapsed < slow_elapsed,
        "expected prefiltered ({fast_elapsed:?}) < unprefiltered ({slow_elapsed:?})"
    );
}
