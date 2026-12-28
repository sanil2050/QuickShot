//! Match the actual action, and reserve whole-window exclusions for
//! credential prompts, secure apps, and financial workflows.
use super::contains_phrase;

pub(super) fn words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = None::<char>;
    for c in text.chars() {
        if !c.is_alphanumeric() {
            if !out.is_empty() && !out.ends_with(' ') { out.push(' '); }
        } else {
            if c.is_ascii_uppercase() && previous.is_some_and(|p|p.is_ascii_lowercase()) {
                out.push(' ');
            }
            out.push(c.to_ascii_lowercase());
        }
        previous = Some(c);
    }
    out.truncate(out.trim_end().len());
    out
}

fn any(text: &str, terms: &[&str]) -> bool {
    terms.iter().any(|t|contains_phrase(text,t))
}

pub(crate) fn protected_app(process: &str) -> bool {
    matches!(process.trim().to_ascii_lowercase().as_str(),
        "credentialuibroker.exe" | "consent.exe" | "logonui.exe" | "lockapp.exe"
        | "keepass.exe" | "keepassxc.exe" | "1password.exe" | "bitwarden.exe" | "lastpass.exe")
}

fn protected_context(text: &str) -> bool {
    any(text,&[
        "password","passwords","passcode","passwd","passphrase","pin code","enter pin",
        "enter your pin","verify pin","windows hello","otp","2fa","mfa","two factor","one time code",
        "security key","credential","credentials","sign in","signin","log in","login",
        "user account control","unlock account","unlock vault","credit card","debit card","card number",
        "confirm order","place order","confirm purchase","checkout","send money","payment","payments",
        "allow access","money transfer","wire transfer","bank transfer","transfer funds",
        "transfer money","online banking","bank account","cvv","cvc",
    ])
}

pub(crate) fn visual(process:&str,title:&str,label:&str) -> bool {
    if protected_app(process) {return true}
    let title=words(title);
    let target=words(label);
    protected_context(&title) || protected_context(&target)
        || matches!(title.as_str(),"pin"|"unlock"|"bank")
        || any(&target,&["delete","remove","transfer","purchase","uninstall","erase","wipe",
          "unlock","bank","pay","buy","pin","allow access"])
}

// A custom control has less reliable metadata than a normal Edit. Be more
// conservative with keyboard input than with a point-scoped toolbar lookup.
pub(crate) fn custom_text(process:&str, title:&str)->bool {
    let title=words(title);
    protected_app(process) || protected_context(&title)
        || any(&title,&["bank","banking","transfer","unlock","pin","pay","buy"])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_titles_do_not_disable_navigation() {
        for title in ["Pinterest", "Pinned tabs", "How to unlock layers - YouTube",
            "Buy vs rent", "Transfer - Explorer", "How to remove an object", "Pay attention"] {
            assert!(!visual("app.exe",title,"Eraser Tool"),"{title}");
            assert!(!visual("app.exe",title,""),"{title}");
        }
        assert!(!visual("paint.exe","Untitled - Paint","Magic Eraser"));
        assert!(!visual("app.exe","Design","Layer Properties"));
    }
    #[test]
    fn sensitive_actions_and_custom_text_remain_protected() {
        for t in ["Erase All", "Pay", "Confirm_Order", "DeleteAll", "Security-Key", "Transfer", "Sign-In", "CVV", "PIN"] {
            assert!(visual("app.exe","Layer",t),"{t}");
        }
        for t in ["Bank", "Checkout", "Confirm order", "CVV", "CVC", "PIN code", "Security key", "Transfer"] {
            assert!(custom_text("app.exe",t),"{t}");
        }
        assert!(visual("KeePassXC.exe","Drawing","Brush"));
        assert!(visual("app.exe","Enter your PIN","Tool"));
        assert!(visual("app.exe","Wire Transfer","View"));
        assert!(!custom_text("app.exe","Pinterest - Pinned layers"));
    }
}
