use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use anyhow::{Context as _, Result, bail};
use block2::RcBlock;
use futures::channel::oneshot;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread as _, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_authentication_services::{
    ASWebAuthenticationPresentationContextProviding, ASWebAuthenticationSession,
    ASWebAuthenticationSessionCallback,
};
use objc2_foundation::{NSError, NSString, NSURL};
use objc2_ui_kit::{UIApplication, UIWindow, UIWindowScene};
use url::Url;

pub const REDIRECT: &str = "com.ciart.studio:/callback";
const SCHEME: &str = "com.ciart.studio";

type Completion = RcBlock<dyn Fn(*mut NSURL, *mut NSError)>;

thread_local! {
    static ACTIVE: RefCell<Option<(Retained<ASWebAuthenticationSession>, Retained<Anchor>, Completion)>> =
        const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CiartStudioSignInAnchor"]
    struct Anchor;

    unsafe impl NSObjectProtocol for Anchor {}

    unsafe impl ASWebAuthenticationPresentationContextProviding for Anchor {
        #[unsafe(method_id(presentationAnchorForWebAuthenticationSession:))]
        fn anchor(&self, _session: &ASWebAuthenticationSession) -> Retained<NSObject> {
            window(self.mtm())
        }
    }
);

fn window(mtm: MainThreadMarker) -> Retained<NSObject> {
    let application = UIApplication::sharedApplication(mtm);
    let found = application
        .connectedScenes()
        .iter()
        .filter_map(|scene| scene.downcast::<UIWindowScene>().ok())
        .find_map(|scene| scene.keyWindow().or_else(|| scene.windows().firstObject()));
    match found {
        Some(window) => upcast(window),
        None => NSObject::new(),
    }
}

fn upcast(window: Retained<UIWindow>) -> Retained<NSObject> {
    Retained::into_super(Retained::into_super(Retained::into_super(window)))
}

pub fn start(authorize_url: &str) -> Result<oneshot::Receiver<Result<String>>> {
    let mtm = MainThreadMarker::new().context("메인 스레드가 아님")?;
    let url = NSURL::URLWithString(&NSString::from_str(authorize_url)).context("잘못된 로그인 주소")?;
    let (sender, receiver) = oneshot::channel();
    let sender = Cell::new(Some(sender));
    let completion: Completion = RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
        let result = unsafe { parse(url.as_ref(), error.as_ref()) };
        if let Some(sender) = sender.take() {
            let _ = sender.send(result);
        }
    });
    let callback = unsafe {
        ASWebAuthenticationSessionCallback::callbackWithCustomScheme(&NSString::from_str(SCHEME))
    };
    let session = unsafe {
        ASWebAuthenticationSession::initWithURL_callback_completionHandler(
            ASWebAuthenticationSession::alloc(),
            &url,
            &callback,
            RcBlock::as_ptr(&completion),
        )
    };
    let anchor: Retained<Anchor> = unsafe { msg_send![Anchor::alloc(mtm), init] };
    unsafe {
        session.setPresentationContextProvider(Some(ProtocolObject::from_ref(&*anchor)));
        session.setPrefersEphemeralWebBrowserSession(false);
    }
    if !unsafe { session.start() } {
        bail!("로그인 창을 열 수 없음");
    }
    ACTIVE.with(|active| active.replace(Some((session, anchor, completion))));
    Ok(receiver)
}

fn parse(url: Option<&NSURL>, error: Option<&NSError>) -> Result<String> {
    if let Some(error) = error {
        bail!("{}", error.localizedDescription());
    }
    let text = url
        .and_then(|url| url.absoluteString())
        .context("로그인 응답 없음")?
        .to_string();
    let url = Url::parse(&text)?;
    let query: HashMap<_, _> = url.query_pairs().collect();
    if let Some(error) = query.get("error") {
        bail!("{error}");
    }
    Ok(query.get("token").context("token 없음")?.to_string())
}
