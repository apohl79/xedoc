import SwiftUI
import WebKit

enum HostLoadError {
    case certificate
    case connection(String)
    case notificationSession(String)

    var message: String {
        switch self {
        case .certificate:
            return "This host’s certificate is not trusted. Set up its verified Xedoc CA, then retry."
        case .connection(let message):
            return message
        case .notificationSession(let message):
            return message
        }
    }
}

struct HostWebView: UIViewRepresentable {
    let url: URL
    let reload: Int
    @Binding var error: HostLoadError?
    let route: MobileSessionRoute?
    let onRouteHandled: (Bool) -> Void
    let disconnect: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeUIView(context: Context) -> MobileWebView {
        let configuration = WKWebViewConfiguration()
        if let store = HostDevicePairing.dataStore(for: url) { configuration.websiteDataStore = store }
        if UIDevice.current.userInterfaceIdiom == .phone {
            configuration.userContentController.addUserScript(WKUserScript(
                source: "document.documentElement.classList.add('ios-phone');",
                injectionTime: .atDocumentStart,
                forMainFrameOnly: false
            ))
        }
        configuration.userContentController.add(context.coordinator, name: "xedocNotifications")
        configuration.userContentController.add(context.coordinator, contentWorld: .defaultClient, name: "xedocWebsite")
        do {
            for name in ["WebsiteLinks", "Mobile", "TUIControls", "TerminalGestures", "Notifications"] {
                guard let scriptURL = Bundle.main.url(forResource: name, withExtension: "js")
                else { throw CocoaError(.fileNoSuchFile) }
                let script = try String(contentsOf: scriptURL, encoding: .utf8)
                configuration.userContentController.addUserScript(WKUserScript(
                    source: script, injectionTime: name == "WebsiteLinks" ? .atDocumentStart : .atDocumentEnd,
                    forMainFrameOnly: name == "Notifications",
                    in: name == "WebsiteLinks" ? .defaultClient : .page
                ))
            }
        } catch {
            DispatchQueue.main.async { self.error = .connection("Could not load mobile controls: \(error.localizedDescription)") }
        }
        let view = MobileWebView(frame: .zero, configuration: configuration)
        view.navigationDelegate = context.coordinator
        view.uiDelegate = context.coordinator
        view.isOpaque = false
        view.backgroundColor = .systemBackground
        view.scrollView.contentInsetAdjustmentBehavior = .never
        view.load(URLRequest(url: url))
        return view
    }

    func updateUIView(_ view: MobileWebView, context: Context) {
        context.coordinator.parent = self
        context.coordinator.updateRoute(route, in: view)
        if context.coordinator.reload != reload {
            context.coordinator.reload = reload
            view.load(URLRequest(url: url))
        }
    }

    static func dismantleUIView(_ view: MobileWebView, coordinator: Coordinator) {
        view.navigationDelegate = nil
        coordinator.invalidate()
        view.configuration.userContentController.removeScriptMessageHandler(forName: "xedocNotifications")
        view.configuration.userContentController.removeScriptMessageHandler(forName: "xedocWebsite", contentWorld: .defaultClient)
    }

    final class Coordinator: NSObject, WKNavigationDelegate, WKUIDelegate, WKScriptMessageHandler {
        var parent: HostWebView
        var reload: Int
        private var pageReady = false
        private var routeInFlight: MobileSessionRoute?
        private var handledRoute: MobileSessionRoute?
        private var invalidated = false
        private var lifecycleObservers: [NSObjectProtocol] = []
        private var pendingAuthentication: [(
            challenge: URLAuthenticationChallenge,
            completion: (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
        )] = []

        init(_ parent: HostWebView) {
            self.parent = parent
            reload = parent.reload
            handledRoute = nil
            super.init()
            for name in [UIApplication.didBecomeActiveNotification, UIApplication.protectedDataDidBecomeAvailableNotification] {
                lifecycleObservers.append(NotificationCenter.default.addObserver(
                    forName: name, object: nil, queue: .main
                ) { [weak self] _ in
                    guard let self else { return }
                    let pending = self.pendingAuthentication
                    self.pendingAuthentication.removeAll()
                    for item in pending {
                        self.authenticate(item.challenge, completionHandler: item.completion)
                    }
                })
            }
        }

        deinit {
            for observer in lifecycleObservers { NotificationCenter.default.removeObserver(observer) }
        }

        func invalidate() {
            invalidated = true
            let pending = pendingAuthentication
            pendingAuthentication.removeAll()
            for item in pending { item.completion(.cancelAuthenticationChallenge, nil) }
        }

        func updateRoute(_ route: MobileSessionRoute?, in webView: WKWebView) {
            if handledRoute != route { handledRoute = nil }
            if routeInFlight != route { routeInFlight = nil }
            openPendingRouteIfReady(in: webView)
        }

        func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
            pageReady = false
        }

        private func openPendingRouteIfReady(in webView: WKWebView) {
            guard pageReady, let route = parent.route,
                  routeInFlight == nil, handledRoute != route
            else { return }
            routeInFlight = route
            webView.callAsyncJavaScript(
                "return await window.xedocOpenSession(route)",
                arguments: ["route": route.info], in: nil, in: .page
            ) { [weak self] result in
                guard let self, self.parent.route == route else { return }
                self.routeInFlight = nil
                if case .failure(let error) = result {
                    self.pageReady = false
                    self.parent.error = .notificationSession("Could not open the notified session: \(error.localizedDescription)")
                    self.parent.onRouteHandled(false)
                } else {
                    self.handledRoute = route
                    if case .some(.notificationSession(_)) = self.parent.error { self.parent.error = nil }
                    self.parent.onRouteHandled(true)
                }
            }
        }

        func webView(
            _ webView: WKWebView,
            requestMediaCapturePermissionFor origin: WKSecurityOrigin,
            initiatedByFrame frame: WKFrameInfo,
            type: WKMediaCaptureType,
            decisionHandler: @escaping (WKPermissionDecision) -> Void
        ) {
            let expectedPort = parent.url.port ?? (parent.url.scheme == "https" ? 443 : 80)
            let frameOrigin = frame.securityOrigin
            let isSessionFrame = frame.request.url?.path.hasPrefix("/session-ui/") == true
            guard !invalidated,
                  frame.isMainFrame || isSessionFrame,
                  type == .microphone,
                  origin.protocol == parent.url.scheme,
                  origin.host == parent.url.host,
                  origin.port == expectedPort,
                  frameOrigin.protocol == parent.url.scheme,
                  frameOrigin.host == parent.url.host,
                  frameOrigin.port == expectedPort
            else {
                decisionHandler(.deny)
                return
            }
            decisionHandler(.prompt)
        }

        func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
            guard let source = message.frameInfo.request.url,
                  source.scheme == parent.url.scheme, source.host == parent.url.host,
                  (source.port ?? 443) == (parent.url.port ?? 443)
            else { return }
            guard let body = message.body as? [String: Any] else { return }
            if message.name == "xedocWebsite" {
                guard let text = body["url"] as? String, text.utf8.count <= 16_384,
                      let target = URL(string: text), let scheme = target.scheme?.lowercased(),
                      ["http", "https", "slack"].contains(scheme),
                      target.user == nil, target.password == nil
                else { return }
                if scheme != "slack" {
                    guard target.host != nil else { return }
                    let sameOrigin = target.scheme == parent.url.scheme && target.host == parent.url.host
                        && (target.port ?? 443) == (parent.url.port ?? 443)
                    guard !sameOrigin else { return }
                }
                UIApplication.shared.open(target)
                return
            }
            guard message.frameInfo.isMainFrame else { return }
            switch body["kind"] as? String {
            case "pushReady":
                if let view = message.webView {
                    pageReady = body["ready"] as? Bool ?? true
                    if pageReady {
                        PushSubscription.shared.ready(view)
                        openPendingRouteIfReady(in: view)
                    }
                }
            case "disconnect":
                parent.disconnect()
            default:
                MobileNotifications.shared.receive(body, host: parent.url)
            }
        }

        func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
            (webView as? MobileWebView)?.updateSidebar()
        }

        func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
            showError(error)
        }

        func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
            showError(error)
        }

        func webView(_ webView: WKWebView, didReceive challenge: URLAuthenticationChallenge,
                     completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
            authenticate(challenge, completionHandler: completionHandler)
        }

        private func authenticate(_ challenge: URLAuthenticationChallenge,
                                  completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
            guard !invalidated else {
                completionHandler(.cancelAuthenticationChallenge, nil)
                return
            }
            // Pairing credentials are unlock-only; a locked Keychain is not a host identity failure.
            guard UIApplication.shared.applicationState == .active, UIApplication.shared.isProtectedDataAvailable else {
                pendingAuthentication.append((challenge, completionHandler))
                return
            }
            HostDevicePairing.authenticate(challenge, for: parent.url) { disposition, credential in
                if disposition == .cancelAuthenticationChallenge {
                    self.parent.error = .connection("Host identity verification failed. Obtain a new pairing invitation directly from your trusted host.")
                }
                completionHandler(disposition, credential)
            }
        }

        private func showError(_ error: Error) {
            let code = (error as NSError).code
            guard code != NSURLErrorCancelled else { return }
            if [NSURLErrorServerCertificateUntrusted, NSURLErrorServerCertificateHasBadDate,
                NSURLErrorServerCertificateHasUnknownRoot, NSURLErrorServerCertificateNotYetValid].contains(code) {
                parent.error = .certificate
            } else {
                parent.error = .connection(error.localizedDescription)
            }
        }

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            guard let url = action.request.url else { decisionHandler(.cancel); return }
            let sameOrigin = url.scheme == parent.url.scheme && url.host == parent.url.host
                && (url.port ?? 443) == (parent.url.port ?? 443)
            if sameOrigin || url.absoluteString == "about:blank" {
                decisionHandler(.allow)
            } else {
                decisionHandler(.cancel)
                if action.navigationType == .linkActivated, ["http", "https"].contains(url.scheme) {
                    UIApplication.shared.open(url)
                }
            }
        }

        func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                     for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
            if action.targetFrame == nil, let url = action.request.url,
               ["http", "https"].contains(url.scheme) {
                UIApplication.shared.open(url)
            }
            return nil
        }
    }
}

final class MobileWebView: WKWebView, UIGestureRecognizerDelegate {
    private var landscape: Bool?

    override init(frame: CGRect, configuration: WKWebViewConfiguration) {
        super.init(frame: frame, configuration: configuration)
        let swipe = UIPanGestureRecognizer(target: self, action: #selector(swiped))
        swipe.maximumNumberOfTouches = 1
        swipe.cancelsTouchesInView = false
        swipe.delaysTouchesBegan = false
        swipe.delaysTouchesEnded = false
        swipe.delegate = self
        addGestureRecognizer(swipe)
    }

    required init?(coder: NSCoder) { nil }

    override func layoutSubviews() {
        super.layoutSubviews()
        scrollView.pinchGestureRecognizer?.isEnabled = false
        scrollView.bouncesZoom = false
        scrollView.bounces = false
        scrollView.alwaysBounceHorizontal = false
        let current = window?.windowScene?.interfaceOrientation.isLandscape ?? false
        if landscape != current { updateSidebar() }
    }

    func updateSidebar() {
        landscape = window?.windowScene?.interfaceOrientation.isLandscape ?? false
        let docked = UIDevice.current.userInterfaceIdiom == .pad && landscape == true
        evaluateJavaScript("window.xedocMobileSidebar?.('layout', \(docked))", completionHandler: nil)
    }

    @objc private func swiped(_ recognizer: UIPanGestureRecognizer) {
        guard recognizer.state == .ended else { return }
        let movement = recognizer.translation(in: self)
        guard abs(movement.x) >= 60, abs(movement.x) > abs(movement.y) * 1.5 else { return }
        let action = movement.x > 0 ? "show" : "hide"
        let end = recognizer.location(in: self)
        let start = CGPoint(x: end.x - movement.x, y: end.y - movement.y)
        evaluateJavaScript("""
            if (!window.xedocMobileTerminalAtPoint?.(\(start.x), \(start.y))) {
                window.xedocMobileSidebar?.('\(action)')
            }
            """, completionHandler: nil)
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer,
                           shouldRecognizeSimultaneouslyWith otherGestureRecognizer: UIGestureRecognizer) -> Bool {
        true
    }
}
