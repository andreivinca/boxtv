//! Cine are voie în BoxTV. Parolele stau în baza de date, doar ca rezumat.
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::Result;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Form, Json, Router};
use base64::{Engine, engine::general_purpose::STANDARD};
use minijinja::context;
use serde_json::json;
use sha2::{Digest, Sha256};
use sha_crypt::{PasswordVerifier, ShaCrypt};

use crate::avatars;
use crate::db::{Db, Person, now};
use crate::web::{self, Failure, Fields, Reply, bad, blocking, field};

/// Utilizatorul cu care s-a intrat. Numele gol e parola comună, valabilă cu orice nume.
#[derive(Clone, Debug, PartialEq)]
pub struct User(pub String);

/// Cât rămâne conectat un dispozitiv de la ultima folosire; browserele nu păstrează un cookie mai mult.
const KEEP: i64 = 400 * 24 * 3600;

pub struct Auth {
    db: Db,
    /// Ține loc de parolă până e aleasă una.
    pub code: String,
    /// Ultima parolă corectă a fiecăruia și rezumatul ei, ca Argon2 să nu ruleze la fiecare cerere.
    known: Mutex<HashMap<String, (String, String)>>,
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn digest(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let mut out = [0; 32];
    argon2::Argon2::default()
        .hash_password_into(password.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow::anyhow!("Parola nu poate fi verificată: {e}"))?;
    Ok(out)
}

/// Durata nu depinde de poziția primei diferențe.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Forma păstrată: „argon2|sare|rezumat”, în base64.
pub fn stored(salt: &str, hash: &str) -> String {
    format!("argon2|{salt}|{hash}")
}

fn matches(given: &str, hash: &str) -> bool {
    // Parolele aduse din nginx rămân în forma lor până la prima schimbare.
    if hash.starts_with('$') {
        return ShaCrypt::default().verify_password(given.as_bytes(), hash).is_ok();
    }
    let mut parts = hash.split('|').skip(1).map(|p| STANDARD.decode(p));
    let (Some(Ok(salt)), Some(Ok(hash))) = (parts.next(), parts.next()) else { return false };
    digest(given, &salt).is_ok_and(|d| same(&d, &hash))
}

pub fn long_enough(password: &str) -> Reply<()> {
    if password.chars().count() < 8 { Err(bad("Parola trebuie să aibă cel puțin 8 caractere")) } else { Ok(()) }
}

/// Fără `field`: spațiile de la capete fac parte din parolă.
pub fn secret<'a>(f: &'a Fields, key: &str) -> &'a str {
    f.get(key).map_or("", |p| p.as_str())
}

/// Parola nouă, scrisă de două ori la fel.
fn twice(f: &Fields) -> Reply<&str> {
    let password = secret(f, "password");
    if password != secret(f, "again") { Err(bad("Parolele noi nu sunt la fel")) } else { Ok(password) }
}

impl Auth {
    pub fn new(db: Db) -> Result<Self> {
        // 32 de semne, deci fiecare octet dă o alegere uniformă.
        let code = random::<10>()?.iter().map(|b| b"abcdefghijkmnpqrstuvwxyz23456789"[*b as usize % 32] as char).collect();
        Ok(Self { db, code, known: Mutex::default() })
    }

    pub fn has_password(&self) -> Result<bool> {
        Ok(!self.db.users()?.is_empty())
    }

    /// Utilizatorul căruia îi aparține parola, dacă e corectă.
    pub fn accepts(&self, name: &str, given: &str) -> Result<Option<User>> {
        let users = self.db.users()?;
        let found = users.iter().find(|u| u.0.to_lowercase() == name.to_lowercase()).or_else(|| users.iter().find(|u| u.0.is_empty()));
        // După schimbarea parolei rezumatul diferă, deci cea veche nu mai trece de aici.
        let seen = |user: &str, hash: &str| {
            self.known.lock().unwrap().get(user).is_some_and(|(p, h)| h == hash && same(p.as_bytes(), given.as_bytes()))
        };
        if let Some((user, hash)) = found && seen(user, hash) {
            return Ok(Some(User(user.clone())));
        }
        // Celelalte cereri așteaptă la rând, ceea ce încetinește ghicirea parolei.
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let accepted = match found {
            None if users.is_empty() => same(self.code.as_bytes(), given.as_bytes()).then(|| User(String::new())),
            None => None,
            Some((user, hash)) => (seen(user, hash) || matches(given, hash)).then(|| {
                self.known.lock().unwrap().insert(user.clone(), (given.into(), hash.clone()));
                User(user.clone())
            }),
        };
        if accepted.is_none() {
            thread::sleep(Duration::from_millis(400));
        }
        Ok(accepted)
    }

    pub fn set(&self, user: &str, password: &str) -> Reply<()> {
        long_enough(password)?;
        let salt = random::<16>()?;
        self.db.set_password(user, &stored(&STANDARD.encode(salt), &STANDARD.encode(digest(password, &salt)?)))?;
        Ok(())
    }

    /// Prima parolă, aleasă la pregătire.
    pub fn first(&self, f: &Fields) -> Reply<()> {
        self.set("", secret(f, "password"))
    }

    pub fn profile(&self, id: i64) -> Reply<Person> {
        let found = self.db.profiles()?.into_iter().find(|p| p.id == id);
        found.ok_or_else(|| Failure(StatusCode::NOT_FOUND, "Profilul nu există".into()))
    }

    /// Oricine din casă poate schimba orice parolă, dacă o confirmă cu a lui.
    /// Întoarce cookie-ul nou când și-o schimbă pe a sa; celelalte dispozitive ale profilului ies din cont.
    pub fn change(&self, me: &str, id: i64, f: &Fields) -> Reply<Option<Cookie>> {
        let profile = self.profile(id)?;
        if self.accepts(me, secret(f, "current"))?.is_none_or(|u| u.0 != me) {
            return Err(Failure(StatusCode::FORBIDDEN, "Parola ta actuală nu este corectă".into()));
        }
        self.set(&profile.name, twice(f)?)?;
        if profile.name == me {
            return Ok(Some(self.remember_only(me)?));
        }
        self.db.delete_sessions(&profile.name, now() - KEEP)?;
        Ok(None)
    }

    /// Primul profil îl conectează și pe cel care l-a făcut.
    pub fn create(&self, f: &Fields) -> Reply<Option<Cookie>> {
        let (name, avatar) = self.described(f, None)?;
        let password = twice(f)?;
        let first = !self.has_password()?;
        self.set(&name, password)?;
        let id = self.db.profiles()?.into_iter().find(|p| p.name == name).map_or(0, |p| p.id);
        self.db.save_profile(id, &name, &avatar)?;
        if !first {
            return Ok(None);
        }
        // Conectările făcute cu codul din terminal nu mai sunt valabile.
        self.db.delete_sessions("", now() - KEEP)?;
        Ok(Some(self.remember(&name)?))
    }

    pub fn describe(&self, id: i64, f: &Fields) -> Reply<()> {
        let (name, avatar) = self.described(f, Some(&self.profile(id)?))?;
        Ok(self.db.save_profile(id, &name, &avatar)?)
    }

    pub fn delete(&self, me: &str, id: i64) -> Reply<()> {
        if self.profile(id)?.name == me {
            return Err(bad("Nu îți poți șterge propriul profil"));
        }
        Ok(self.db.delete_profile(id)?)
    }

    /// Numele și avatarul din formular.
    fn described(&self, f: &Fields, old: Option<&Person>) -> Reply<(String, String)> {
        let (name, avatar) = (field(f, "name"), field(f, "avatar"));
        // Parola aleasă la pregătire nu are nume până nu i se dă unul.
        if name.is_empty() && old.is_none_or(|p| !p.name.is_empty()) {
            return Err(bad("Scrie un nume"));
        }
        if name.chars().count() > 30 || name.chars().any(|c| c.is_control() || c == ':') {
            return Err(bad("Numele are cel mult 30 de caractere, fără „:”"));
        }
        let taken = |p: &Person| old.is_none_or(|o| o.id != p.id) && p.name.to_lowercase() == name.to_lowercase();
        if self.db.profiles()?.iter().any(taken) {
            return Err(bad("Există deja un profil cu acest nume"));
        }
        if !avatars::exists(avatar) {
            return Err(bad("Alege un avatar"));
        }
        Ok((name.into(), avatar.into()))
    }

    /// Conectează dispozitivul și întoarce cookie-ul lui. În bază ajunge doar rezumatul.
    pub fn remember(&self, user: &str) -> Result<Cookie> {
        let token: String = random::<32>()?.iter().map(|b| format!("{b:02x}")).collect();
        self.db.save_session(&summary(&token), user)?;
        Ok(cookie(&token, KEEP))
    }

    /// După schimbarea parolei rămâne conectat doar dispozitivul de pe care s-a făcut.
    pub fn remember_only(&self, user: &str) -> Result<Cookie> {
        self.db.delete_sessions(user, now() - KEEP)?;
        self.remember(user)
    }

    pub fn forget(&self, headers: &HeaderMap) -> Result<Cookie> {
        if let Some(token) = token(headers) {
            self.db.delete_session(&summary(token))?;
        }
        Ok(cookie("", 0))
    }

    /// Utilizatorul conectat și, o dată pe zi, cookie-ul prelungit.
    fn session(&self, token: &str) -> Result<Option<(User, Option<Cookie>)>> {
        let Some((user, at)) = self.db.session(&summary(token))?.filter(|s| s.1 > now() - KEEP) else { return Ok(None) };
        let old = now() - at > 24 * 3600;
        if old {
            self.db.save_session(&summary(token), &user)?;
        }
        Ok(Some((User(user), old.then(|| cookie(token, KEEP)))))
    }
}

pub type Cookie = [(header::HeaderName, String); 1];

fn cookie(token: &str, seconds: i64) -> Cookie {
    // Fără `Secure`: în rețeaua locală BoxTV merge prin HTTP.
    [(header::SET_COOKIE, format!("boxtv={token}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Lax"))]
}

fn token(headers: &HeaderMap) -> Option<&str> {
    let all = headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok());
    all.flat_map(|v| v.split(';')).find_map(|c| c.trim().strip_prefix("boxtv=")).filter(|t| !t.is_empty())
}

/// Tokenul e aleator, deci ajunge un rezumat rapid.
fn summary(token: &str) -> String {
    STANDARD.encode(Sha256::digest(token.as_bytes()))
}

/// Până la alegerea parolei, doar cineva de pe acest calculator intră fără cod.
/// `Host` trebuie să fie local, altfel un site străin ar putea ajunge aici prin DNS.
fn local(peer: SocketAddr, headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or_default();
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n);
    peer.ip().is_loopback()
        && matches!(name, "localhost" | "127.0.0.1" | "[::1]")
        && !["x-forwarded-for", "x-real-ip", "forwarded"].iter().any(|h| headers.contains_key(*h))
}

fn credentials(headers: &HeaderMap) -> Option<(String, String)> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, data) = value.split_once(' ')?;
    let text = String::from_utf8(STANDARD.decode(data.trim()).ok()?).ok()?;
    scheme.eq_ignore_ascii_case("basic").then(|| text.split_once(':').map(|(n, p)| (n.into(), p.into())))?
}

/// Pune în fața paginilor intrarea cu parolă.
pub fn protect(auth: Arc<Auth>, pages: Router) -> Router {
    Router::new()
        .route("/api/login", post(login))
        .with_state(auth.clone())
        .fallback_service(pages.layer(middleware::from_fn_with_state(auth, layer)))
        .layer(middleware::from_fn(web::guard))
}

async fn login(State(auth): State<Arc<Auth>>, Form(f): Form<Fields>) -> Reply<Response> {
    blocking(move || {
        let Some(user) = auth.accepts(field(&f, "username"), secret(&f, "password"))? else {
            return Err(Failure(StatusCode::FORBIDDEN, "Datele nu sunt corecte".into()));
        };
        Ok((auth.remember(&user.0)?, Json(json!({"reload": true}))).into_response())
    })
    .await
}

async fn layer(State(auth): State<Arc<Auth>>, ConnectInfo(peer): ConnectInfo<SocketAddr>, mut request: Request, next: Next) -> Response {
    // Pagina de intrare are nevoie de stil și de imagini.
    if request.uri().path().starts_with("/static/") {
        return next.run(request).await;
    }
    let (given, near) = (credentials(request.headers()), local(peer, request.headers()));
    let token = token(request.headers()).map(String::from);
    let api = request.uri().path().starts_with("/api/");
    let found = blocking(move || {
        if near && !auth.has_password()? {
            return Ok(Ok((User(String::new()), None)));
        }
        if let Some(session) = token.map(|t| auth.session(&t)).transpose()?.flatten() {
            return Ok(Ok(session));
        }
        // Pentru scripturi; browserul folosește pagina de intrare.
        if let Some((name, password)) = given && let Some(user) = auth.accepts(&name, &password)? {
            return Ok(Ok((user, None)));
        }
        if api {
            return Ok(Err(Json(json!({"error": "Trebuie să intri din nou. Reîncarcă pagina."})).into_response()));
        }
        let users = auth.db.users()?;
        let page = web::bare_page("login.html", context! { code => users.is_empty(), named => users.iter().any(|u| !u.0.is_empty()), shared => users.iter().any(|u| u.0.is_empty()) })?;
        Ok(Err(page.into_response()))
    })
    .await;
    match found {
        Ok(Ok((user, cookie))) => {
            request.extensions_mut().insert(user);
            let mut response = next.run(request).await;
            for (name, value) in cookie.into_iter().flatten() {
                if let Ok(value) = HeaderValue::from_str(&value) {
                    response.headers_mut().append(name, value);
                }
            }
            response
        }
        Ok(Err(page)) => (StatusCode::UNAUTHORIZED, page).into_response(),
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(current: &str, new: &str, again: &str) -> Fields {
        [("current", current), ("password", new), ("again", again)].map(|(k, v)| (k.into(), v.into())).into()
    }

    #[test]
    fn code_then_shared_password() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("a.db")).unwrap();
        let a = Auth::new(db.clone()).unwrap();
        let ok = |p: &str| a.accepts("oricine", p).unwrap().is_some();
        assert!(ok(&a.code) && !ok("") && !a.has_password().unwrap());
        assert!(a.first(&form("", "scurt", "")).is_err() && !a.has_password().unwrap());
        a.first(&form("", "parola veche", "")).ok().unwrap();
        assert!(ok("parola veche") && ok("parola veche") && !ok(&a.code) && !ok("parola vech"));
        assert!(a.change("", 1, &form("gresita", "parola nouă", "parola nouă")).is_err());
        assert!(a.change("", 1, &form("parola veche", "scurt", "scurt")).is_err());
        assert!(a.change("", 1, &form("parola veche", "parola nouă", "parola noua")).is_err() && ok("parola veche"));
        a.change("", 1, &form("parola veche", "parola nouă", "parola nouă")).ok().unwrap();
        assert!(!ok("parola veche") && ok("parola nouă"));
        assert!(Auth::new(db).unwrap().accepts("", "parola nouă").unwrap().is_some());
    }

    #[test]
    fn devices_stay_signed_in() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("a.db")).unwrap();
        let a = Auth::new(db.clone()).unwrap();
        a.set("ana", "parola veche").ok().unwrap();
        a.set("ion", "parola lui ion").ok().unwrap();
        let value = |c: Cookie| c[0].1.split(['=', ';']).nth(1).unwrap().to_string();
        let (phone, laptop, ion) = (value(a.remember("ana").unwrap()), value(a.remember("ana").unwrap()), value(a.remember("ion").unwrap()));
        let who = |t: &str| a.session(t).unwrap().map(|s| s.0.0);
        assert_eq!((who(&phone).as_deref(), who(&ion).as_deref(), who("altceva")), (Some("ana"), Some("ion"), None));
        // Nefolosit de o zi se prelungește, de peste 400 expiră.
        let age = |days: i64| db.run("UPDATE sessions SET at=?1 WHERE user='ion'", [now() - days * 86400]).unwrap();
        age(2);
        assert!(a.session(&ion).unwrap().unwrap().1.is_some() && a.session(&ion).unwrap().unwrap().1.is_none());
        age(401);
        assert!(who(&ion).is_none());
        let kept = value(a.remember_only("ana").unwrap());
        assert!(who(&phone).is_none() && who(&laptop).is_none() && who(&kept).is_some());
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, format!("x=1; boxtv={kept}").parse().unwrap());
        a.forget(&headers).unwrap();
        assert!(who(&kept).is_none());
    }

    #[test]
    fn named_users_change_only_their_password() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("a.db")).unwrap();
        // Făcut cu: openssl passwd -6 -salt abcdefgh 'parola veche'
        for user in ["ana", "ion"] {
            db.set_password(user, "$6$abcdefgh$yquxhEGuEJKzaiaC14THJzBKbduFq2zza1z5srWgoRQi2wxfD/CIZ204YEza3mSJbfu/Iu9p9ZYzXLVUTk2Yh.").unwrap();
        }
        let a = Auth::new(db).unwrap();
        assert_eq!(a.accepts("ana", "parola veche").unwrap(), Some(User("ana".into())));
        assert!(a.accepts("altul", "parola veche").unwrap().is_none() && a.accepts("", "parola veche").unwrap().is_none());
        a.change("ana", 1, &form("parola veche", "parola nouă", "parola nouă")).ok().unwrap();
        assert!(a.accepts("ana", "parola veche").unwrap().is_none() && a.accepts("ana", "parola nouă").unwrap().is_some());
        assert!(a.accepts("ion", "parola veche").unwrap().is_some() && a.accepts("ion", "parola nouă").unwrap().is_none());
        // Pe a altcuiva o schimbă confirmând cu parola proprie, nu cu a lui.
        assert!(a.change("ana", 2, &form("parola veche", "parola trei", "parola trei")).is_err());
        assert!(a.change("ana", 2, &form("parola nouă", "parola trei", "parola trei")).ok().unwrap().is_none());
        assert!(a.accepts("ion", "parola trei").unwrap().is_some() && a.accepts("Ana", "parola nouă").unwrap().is_some());
    }

    #[test]
    fn profiles() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("a.db")).unwrap();
        let a = Auth::new(db.clone()).unwrap();
        let fields = |name: &str, avatar: &str| -> Fields {
            [("name", name), ("avatar", avatar), ("password", "parola lunga"), ("again", "parola lunga")].map(|(k, v)| (k.into(), v.into())).into()
        };
        for (name, avatar) in [("", "urs"), ("a:b", "urs"), ("Ana", "nimic")] {
            assert!(a.create(&fields(name, avatar)).is_err());
        }
        // Doar primul profil conectează dispozitivul.
        assert!(a.create(&fields("Ana", "urs")).ok().unwrap().is_some() && a.create(&fields("Ion", "robot")).ok().unwrap().is_none());
        assert!(a.create(&fields("ana", "robot")).is_err());
        let cookie = a.remember("Ana").unwrap()[0].1.clone();
        let token = cookie.split(['=', ';']).nth(1).unwrap();
        assert!(a.describe(1, &fields("ION", "urs")).is_err());
        a.describe(1, &fields("Ioana", "luna")).ok().unwrap();
        assert_eq!(a.session(token).unwrap().unwrap().0, User("Ioana".into()));
        assert!(a.accepts("Ioana", "parola lunga").unwrap().is_some() && a.accepts("Ana", "parola lunga").unwrap().is_none());
        assert!(a.delete("Ioana", 1).is_err());
        a.delete("Ion", 1).ok().unwrap();
        assert!(a.session(token).unwrap().is_none() && db.profiles().unwrap().len() == 1);
        // Un profil fără avatar îl primește pe primul liber.
        db.set_password("Dan", "x").unwrap();
        assert_eq!(db.profiles().unwrap()[1].avatar, "pisica");
    }

    #[test]
    fn only_this_computer_enters_without_a_code() {
        let ask = |peer: &str, host: &str, extra: Option<&'static str>| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, host.parse().unwrap());
            if let Some(e) = extra { h.insert(e, "1.2.3.4".parse().unwrap()); }
            local(peer.parse().unwrap(), &h)
        };
        assert!(ask("127.0.0.1:5", "localhost:8790", None) && ask("[::1]:5", "[::1]:8790", None));
        assert!(!ask("192.168.1.5:5", "localhost:8790", None));
        assert!(!ask("127.0.0.1:5", "rau.example:8790", None));
        assert!(!ask("127.0.0.1:5", "localhost", Some("x-forwarded-for")));
    }
}
