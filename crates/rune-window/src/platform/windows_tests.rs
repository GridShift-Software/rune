use super::class_name_for;

#[test]
fn class_names_keep_runes_names_until_an_identity_is_set() {
    assert_eq!(class_name_for(None, "RuneDisplayWatch", "DisplayWatch"), "RuneDisplayWatch");
    assert_eq!(class_name_for(Some("Nook"), "RuneDisplayWatch", "DisplayWatch"), "Nook.DisplayWatch");
    assert_eq!(class_name_for(Some("Nook.Probe"), "RuneWindow", "Window"), "Nook.Probe.Window");
}
