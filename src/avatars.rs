//! Avatarele profilurilor: (cod, nume, culoarea pătratului, desenul). Clasa `e` ia culoarea pătratului.
pub const AVATARS: &[(&str, &str, &str, &str)] = &[
    ("pisica", "Pisică", "#f2b84b", r#"<path d="M5 4l4 3h6l4-3v9.500a7 7 0 0 1-14 0z"/><g class="e"><circle cx="9.300" cy="12.300" r="1.150"/><circle cx="14.700" cy="12.300" r="1.150"/><path d="M10.900 15.200h2.200L12 16.600z"/></g>"#),
    ("urs", "Urs", "#e58f65", r#"<circle cx="6.300" cy="7" r="2.800"/><circle cx="17.700" cy="7" r="2.800"/><circle cx="12" cy="13" r="7.500"/><g class="e"><circle cx="9.200" cy="11.500" r="1.100"/><circle cx="14.800" cy="11.500" r="1.100"/><ellipse cx="12" cy="15.800" rx="2.900" ry="2.200"/></g><circle cx="12" cy="15" r=".9"/>"#),
    ("robot", "Robot", "#7fb2e8", r#"<circle cx="12" cy="3.600" r="1.500"/><path d="M11.300 4h1.400v3.500h-1.400z"/><rect x="4.500" y="7" width="15" height="12.500" rx="3.500"/><g class="e"><rect x="8" y="10.500" width="2.400" height="3.200" rx="1"/><rect x="13.600" y="10.500" width="2.400" height="3.200" rx="1"/><rect x="9" y="15.800" width="6" height="1.200" rx=".6"/></g>"#),
    ("fantoma", "Fantomă", "#b9a3ec", r#"<path d="M5 20.500V11a7 7 0 0 1 14 0v9.500l-2.330-2-2.330 2-2.340-2-2.330 2-2.340-2z"/><g class="e"><circle cx="9.500" cy="11" r="1.300"/><circle cx="14.500" cy="11" r="1.300"/></g>"#),
    ("iepure", "Iepure", "#f0a3bd", r#"<ellipse cx="9" cy="6.700" rx="2" ry="4.700"/><ellipse cx="15" cy="6.700" rx="2" ry="4.700"/><circle cx="12" cy="15" r="6.300"/><g class="e"><circle cx="9.700" cy="14.300" r="1.050"/><circle cx="14.300" cy="14.300" r="1.050"/><path d="M11.100 16.600h1.800l-.9 1.100z"/></g>"#),
    ("extraterestru", "Extraterestru", "#8fd18b", r#"<path d="M12 3c5 0 8 3.300 8 7.600C20 15.400 15.400 21 12 21s-8-5.600-8-10.400C4 6.300 7 3 12 3z"/><g class="e"><ellipse cx="8.600" cy="11.800" rx="1.500" ry="2.600" transform="rotate(-32 8.600 11.800)"/><ellipse cx="15.400" cy="11.800" rx="1.500" ry="2.600" transform="rotate(32 15.400 11.800)"/></g>"#),
    ("ciuperca", "Ciupercă", "#f08a80", r#"<path d="M3.500 12.500a8.500 8.500 0 0 1 17 0z"/><path d="M8 13.700h8v3.300a4 4 0 0 1-8 0z"/><g class="e"><circle cx="8.800" cy="9" r="1.500"/><circle cx="14.800" cy="8.200" r="1.700"/><circle cx="10.500" cy="16.600" r=".8"/><circle cx="13.500" cy="16.600" r=".8"/></g>"#),
    ("floricele", "Floricele", "#f5d76e", r#"<circle cx="7.600" cy="8.200" r="2.800"/><circle cx="12" cy="6.200" r="3.200"/><circle cx="16.400" cy="8.200" r="2.800"/><path d="M5 11.500h14l-1.700 9.500H6.700z"/><g class="e"><circle cx="10" cy="15" r="1"/><circle cx="14" cy="15" r="1"/><rect x="10.500" y="17.300" width="3" height="1" rx=".5"/></g>"#),
    ("peste", "Pește", "#6fcfc6", r#"<ellipse cx="10.300" cy="12" rx="7.800" ry="5.500"/><path d="M15.500 12l6.500-5v10z"/><circle class="e" cx="6.800" cy="10.800" r="1.200"/>"#),
    ("stea", "Stea", "#9fb4ff", r#"<path stroke="currentColor" stroke-width="1.500" stroke-linejoin="round" d="M12 3.200l2.700 5.600 6.100.9-4.400 4.300 1 6.100L12 17.200l-5.400 2.900 1-6.100-4.400-4.300 6.100-.9z"/><g class="e"><circle cx="10.200" cy="12" r="1"/><circle cx="13.800" cy="12" r="1"/></g>"#),
    ("inima", "Inimă", "#ff9fa8", r#"<path d="M12 20.500S3.500 15.500 3.500 9.300A4.700 4.700 0 0 1 12 6.700a4.700 4.700 0 0 1 8.500 2.600c0 6.200-8.500 11.200-8.500 11.200z"/><g class="e"><circle cx="9.500" cy="11" r="1.050"/><circle cx="14.500" cy="11" r="1.050"/></g>"#),
    ("luna", "Lună", "#c9c6bd", r#"<path d="M15 3.300a9 9 0 1 0 5.700 12.200A8.500 8.500 0 0 1 15 3.300z"/><circle class="e" cx="8" cy="11.500" r="1.100"/>"#),
];

pub fn exists(code: &str) -> bool {
    AVATARS.iter().any(|a| a.0 == code)
}
