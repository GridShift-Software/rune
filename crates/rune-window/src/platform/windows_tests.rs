use super::{ClassIdentityError, MAX_CLASS_IDENTITY_UNITS, class_name_for, valid_class_identity};

#[test]
fn class_names_keep_runes_names_until_an_identity_is_set() {
    assert_eq!(class_name_for(None, "RuneDisplayWatch", "DisplayWatch"), "RuneDisplayWatch");
    assert_eq!(class_name_for(Some("Nook"), "RuneDisplayWatch", "DisplayWatch"), "Nook.DisplayWatch");
    assert_eq!(class_name_for(Some("Nook.Probe"), "RuneWindow", "Window"), "Nook.Probe.Window");
}

#[test]
fn class_identities_that_cannot_name_a_class_are_refused() {
    assert_eq!(valid_class_identity("  Nook  "), Ok("Nook"));
    assert_eq!(valid_class_identity("   "), Err(ClassIdentityError::Empty));
    assert_eq!(valid_class_identity("Nook\0Probe"), Err(ClassIdentityError::ControlCharacter));
    assert_eq!(valid_class_identity("Nook\nProbe"), Err(ClassIdentityError::ControlCharacter));
    let longest = "n".repeat(MAX_CLASS_IDENTITY_UNITS);
    assert_eq!(valid_class_identity(&longest), Ok(longest.as_str()));
    let over = "n".repeat(MAX_CLASS_IDENTITY_UNITS + 1);
    assert_eq!(valid_class_identity(&over), Err(ClassIdentityError::TooLong { units: MAX_CLASS_IDENTITY_UNITS + 1 }));
    let widest = format!("{longest}.DisplayWatch");
    assert!(widest.encode_utf16().count() < 256, "the longest identity and role fit a class name");
}
