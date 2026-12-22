// Gate 0 only. Build in an x64 MSVC developer prompt, in a scratch directory:
// cl /std:c++17 /EHsc /MT /LD /W4 webauthn_dvc.cpp /Fe:Gate0.dll
// The ActiveX settings follow workstation/desktop.rs (Annex, Copyright (c)
// 2026 mattxslv, MIT, third-party/licenses/annex-LICENSE.txt). This diagnostic
// uses the installed type library, an invisible STA control and a DLL-local
// IWTSPlugin. No AddIns keys or COM registration. The DLL only activates in
// its own diagnostic host. No forwarding, signing, or credential collection.
#define NOMINMAX
#include <windows.h>
#include <bcrypt.h>
#include <wtsapi32.h>
#include <tsvirtualchannels.h>
#include <webauthn.h>
#include <wrl.h>
#include <atomic>
#include <mutex>
#include <cstdio>
#include <cstring>
#include <thread>
#import "mstscax.dll" raw_interfaces_only named_guids
#pragma comment(lib, "ole32")
#pragma comment(lib, "oleaut32")
#pragma comment(lib, "user32")
#pragma comment(lib, "wtsapi32")
#pragma comment(lib, "bcrypt")

using namespace Microsoft::WRL;
using namespace MSTSCLib;
using Classic = RuntimeClassFlags<ClassicCom>;
#define API extern "C" __declspec(dllexport) HRESULT WINAPI
#define TRY(expr) do { HRESULT hr_ = (expr); if (FAILED(hr_)) { record(#expr, hr_); return hr_; } } while (0)

namespace {
std::atomic<bool> hosting, verified, finished, completed;
std::atomic<int> phase;
bool cancelTrial;
std::mutex pendingLock;
ComPtr<IWTSVirtualChannel> pending;
BYTE cancellation[16]{};
char control[] = "RubylightGate0";
constexpr char marker[] = "gate0";
constexpr char dummy[] = "no-such-credential-gate0";
constexpr char challenge[] = R"({"type":"webauthn.get","challenge":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8","origin":"https://gate0.invalid"})";

void record(const char* event, HRESULT hr = S_OK, ULONG value = 0, const char* channel = "") {
    LARGE_INTEGER tick;
    QueryPerformanceCounter(&tick);
    printf("{\"event\":\"%s\",\"hr\":\"0x%08lX\",\"value\":%lu,\"channel\":\"%s\",\"qpc\":%lld}\n",
           event, static_cast<unsigned long>(hr), value, channel, tick.QuadPart);
    fflush(stdout);
}

void encode(char* hex, ULONG n, const BYTE* bytes) {
    for (ULONG i = 0; i < n; ++i) {
        hex[2*i] = "0123456789abcdef"[bytes[i] >> 4];
        hex[2*i+1] = "0123456789abcdef"[bytes[i] & 15];
    }
}

// Pin the entire synthetic fixture observed on build 26300.10253. Only the
// two GUIDs and HWND vary in the negative assertion. The cancel request
// carries the nested cancellationId (not transactionId). This intentionally
// fails closed on other encodings. It is not a general WebAuthn decoder.
enum class Frame { Unknown, Version, Available, Assertion, Cancel };
constexpr ULONG cancellationOffset = 327, cancelRequestOffset = 66;
Frame identify(ULONG n, const BYTE* bytes) {
    BYTE normalized[618]{}, digest[32]{};
    if (n != 201 && n != 618 && n != 226) return Frame::Unknown;
    memcpy(normalized, bytes, n);
    if (n == 618) {
        memset(normalized + 47, 0, 16); // transactionId
        memset(normalized + 198, 0, 4); // webAuthNPara.wnd
        memset(normalized + cancellationOffset, 0, 16);
    } else if (n == 226) {
        memset(normalized + cancelRequestOffset, 0, 16);
    }
    if (BCryptHash(BCRYPT_SHA256_ALG_HANDLE, nullptr, 0, normalized, n, digest, sizeof(digest)) != 0)
        return Frame::Unknown;
    char sha[65]{};
    encode(sha, sizeof(digest), digest);
    if (phase == 1 && !strcmp(sha, "4b14b4fbf7f9227b507a03e652577833a8e6884b56f371ccbbab4bcb981fbf0a"))
        return Frame::Version;
    if (phase == 2 && !strcmp(sha, "d2f722c701128e7ee2e265134cd62df286c0a278c5b935765b414312006ed41f"))
        return Frame::Available;
    if (phase == 3 && !strcmp(sha, "c90df2457a26409dbdec873d54b13802a17d750f4ce36324407c3a839fe73c98"))
        return Frame::Assertion;
    if (phase == 3 && !strcmp(sha, "737e20e354ee001a64b0c0cd89b25598262561ae8b0ab9ce8cd8f596413dbcb1"))
        return Frame::Cancel;
    return Frame::Unknown;
}

void wire(const char* type, ULONG n, const BYTE* bytes) {
    char hex[1237]{};
    if (n > 618) return;
    encode(hex, n, bytes);
    printf("{\"event\":\"%s\",\"bytes\":%lu,\"hex\":\"%s\"}\n", type, n, hex);
    fflush(stdout);
}

class Callback final : public RuntimeClass<Classic, IWTSVirtualChannelCallback> {
public:
    ComPtr<IWTSVirtualChannel> channel;
    const char* name = nullptr;

    HRESULT STDMETHODCALLTYPE OnDataReceived(ULONG n, BYTE* bytes) override {
        record("data", S_OK, n, name);
        if (!verified || !bytes || !n || n > 65536) return channel->Close();
        if (name == control) {
            if (n == sizeof(marker) && !memcmp(bytes, marker, n)) {
                ++phase;
                return channel->Write(n, bytes, nullptr);
            }
            if (n == 4 && !memcmp(bytes, "done", n)) finished = true;
            return S_OK;
        }
        const auto frame = identify(n, bytes);
        const bool version = frame == Frame::Version;
        if (version || frame == Frame::Available) {
            wire(version ? "api_version" : "iuvpaa", n, bytes);
            // [MS-RDPEWA] 2.2.2. No local authenticator, test API version 3.
            DWORD response[] = {S_OK, version ? 3u : 0u};
            auto status = channel->Write(sizeof(response), reinterpret_cast<BYTE*>(response), nullptr);
            wire("reply", sizeof(response), reinterpret_cast<BYTE*>(response));
            record("query_reply", status, response[1], name);
            return status;
        }
        if (frame == Frame::Assertion) {
            wire("negative_assertion", n, bytes);
            if (cancelTrial) {
                std::lock_guard guard(pendingLock);
                if (!pending) {
                    memcpy(cancellation, bytes + cancellationOffset, sizeof(cancellation));
                    pending = channel;
                    record("await_cancel");
                    return S_OK;
                }
            }
        }
        if (cancelTrial && frame == Frame::Cancel) {
            ComPtr<IWTSVirtualChannel> active;
            {
                std::lock_guard guard(pendingLock);
                if (pending && !memcmp(bytes + cancelRequestOffset, cancellation, sizeof(cancellation))) {
                    active.Swap(pending);
                }
            }
            if (active) {
                wire("cancel", n, bytes);
                HRESULT ok = S_OK, cancelled = NTE_USER_CANCELLED;
                auto ack = channel->Write(sizeof(ok), reinterpret_cast<BYTE*>(&ok), nullptr);
                record("cancel_ack", ack);
                wire("cancel_reply", sizeof(ok), reinterpret_cast<BYTE*>(&ok));
                auto status = active->Write(sizeof(cancelled), reinterpret_cast<BYTE*>(&cancelled), nullptr);
                record("cancel_completion", status);
                wire("assertion_reply", sizeof(cancelled), reinterpret_cast<BYTE*>(&cancelled));
                completed = ack == S_OK && status == S_OK;
                return ack;
            }
        }
        // An unknown frame may never produce a positive test result.
        auto status = channel->Close();
        record("close_requested", status, n, name);
        if (frame == Frame::Assertion && !cancelTrial && status == S_OK) completed = true;
        return status;
    }
    HRESULT STDMETHODCALLTYPE OnClose() override {
        record("closed", S_OK, 0, name);
        ComPtr<IWTSVirtualChannel> prior;
        {
            std::lock_guard guard(pendingLock);
            if (pending.Get() == channel.Get()) prior.Swap(pending);
        }
        channel.Reset();
        return S_OK;
    }
};

class Listener final : public RuntimeClass<Classic, IWTSListenerCallback> {
public:
    const char* name = nullptr;
    HRESULT STDMETHODCALLTYPE OnNewChannelConnection(IWTSVirtualChannel* channel, BSTR,
            BOOL* accept, IWTSVirtualChannelCallback** result) override {
        *accept = FALSE;
        *result = nullptr;
        record("opened", S_OK, verified ? 1 : 0, name);
        if (!verified) return S_OK;
        auto cb = Make<Callback>();
        if (!cb) return E_OUTOFMEMORY;
        cb->name = name;
        cb->channel = channel;
        *result = cb.Detach();
        *accept = TRUE;
        return S_OK;
    }
};

class Plugin final : public RuntimeClass<Classic, IWTSPlugin> {
    ComPtr<IWTSListener> listeners[3];
public:
    HRESULT STDMETHODCALLTYPE Initialize(IWTSVirtualChannelManager* manager) override {
        record("initialize");
        const char* names[] = {control, "WebAuthN_Channel", "webauthn"};
        for (int i = 0; i < 3; ++i) {
            auto cb = Make<Listener>();
            if (!cb) return E_OUTOFMEMORY;
            cb->name = names[i];
            auto hr = manager->CreateListener(names[i], 0, cb.Get(), &listeners[i]);
            record("create_listener", hr, !!listeners[i], names[i]);
            if (i < 2 && FAILED(hr)) return hr;
        }
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Connected() override { record("connected"); return S_OK; }
    HRESULT STDMETHODCALLTYPE Disconnected(DWORD reason) override {
        verified = false;
        record("disconnected", S_OK, reason);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE Terminated() override {
        for (auto& listener : listeners) listener.Reset();
        record("terminated");
        return S_OK;
    }
};

ComPtr<IMsRdpClient9> client;
HWND window;
struct Text {
    BSTR value;
    explicit Text(const wchar_t* s) : value(SysAllocString(s)) {}
    ~Text() { SysFreeString(value); }
};

HRESULT configure(const wchar_t* path) {
    ComPtr<IMsRdpClientAdvancedSettings8> options;
    ComPtr<IMsRdpClientSecuredSettings> secured;
    ComPtr<IMsRdpClientNonScriptable5> prompt;
    ComPtr<IMsRdpExtendedSettings> extended;
    TRY(client->get_AdvancedSettings9(&options));
    TRY(client->get_SecuredSettings2(&secured));
    TRY(client.As(&prompt));
    TRY(client.As(&extended));
    TRY(client->put_Server(Text(L"127.0.0.1").value));
    TRY(client->put_DesktopWidth(1280));
    TRY(client->put_DesktopHeight(720));
    TRY(options->put_RDPPort(3389));
    TRY(options->put_EnableCredSspSupport(VARIANT_TRUE));
#define DISABLE(obj, prop) do { \
    VARIANT_BOOL v = VARIANT_TRUE; \
    TRY(obj->put_##prop(VARIANT_FALSE)); \
    TRY(obj->get_##prop(&v)); \
    if (v != VARIANT_FALSE) return E_ACCESSDENIED; \
} while (0)
    DISABLE(prompt, AllowCredentialSaving);
    DISABLE(prompt, PromptForCredentials);
    DISABLE(prompt, AllowPromptingForCredentials);
    DISABLE(options, EnableAutoReconnect);
    DISABLE(options, RedirectDrives);
    DISABLE(options, RedirectPrinters);
    DISABLE(options, RedirectClipboard);
    DISABLE(options, RedirectPorts);
    DISABLE(options, RedirectSmartCards);
    DISABLE(options, RedirectDevices);
    DISABLE(options, RedirectPOSDevices);
    DISABLE(options, AudioCaptureRedirectionMode);
    TRY(options->put_AudioRedirectionMode(2));
    TRY(secured->put_KeyboardHookMode(0));
    VARIANT v{};
    v.vt = VT_BOOL;
    v.boolVal = VARIANT_TRUE;
    Text child(L"ConnectToChildSession");
    TRY(extended->put_Property(child.value, &v));
    Text web(L"RedirectWebAuthn");
    VARIANT read{};
    auto hr = extended->get_Property(web.value, &read);
    record("get_redirect_webauthn", hr, read.vt == VT_BOOL ? !!read.boolVal : 2);
    VariantClear(&read);
    hr = options->put_PluginDlls(Text(path).value);
    record("put_plugin_dlls", hr);
    return hr;
}
} // namespace

API VirtualChannelGetInstance(REFIID iid, ULONG* count, void** objects) {
    if (!hosting || iid != __uuidof(IWTSPlugin)) return E_NOINTERFACE;
    if (!count || (objects && !*count)) return E_INVALIDARG;
    *count = 1;
    record(objects ? "instantiate" : "discover");
    if (objects) {
        auto plugin = Make<Plugin>();
        if (!plugin) return E_OUTOFMEMORY;
        objects[0] = static_cast<IWTSPlugin*>(plugin.Detach());
    }
    return S_OK;
}

// Called only by the ignored test on its own STA. No control is published.
static HRESULT createControl(const wchar_t* path) {
    auto atl = LoadLibraryExW(L"atl.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!atl) return HRESULT_FROM_WIN32(GetLastError());
    auto init = reinterpret_cast<BOOL(WINAPI*)()>(GetProcAddress(atl, "AtlAxWinInit"));
    auto get = reinterpret_cast<HRESULT(WINAPI*)(HWND,IUnknown**)>(GetProcAddress(atl, "AtlAxGetControl"));
    if (!init || !get || !init()) return E_FAIL;
    window = CreateWindowExW(0, L"AtlAxWin", L"{8B918B82-7985-4C24-89DF-C33AD2BBFBCD}",
        WS_POPUP | WS_DISABLED, 0, 0, 1280, 720, nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!window) return HRESULT_FROM_WIN32(GetLastError());
    ComPtr<IUnknown> unknown;
    TRY(get(window, &unknown));
    TRY(unknown.As(&client));
    TRY(configure(path));
    hosting = true;
    auto hr = client->Connect();
    record("connect", hr);
    return hr;
}

static void releaseControl() {
    verified = hosting = false;
    client.Reset();
    if (window) DestroyWindow(window);
    OleUninitialize();
}

API Start(const wchar_t* path, int cancel) {
    cancelTrial = cancel != 0;
    TRY(OleInitialize(nullptr));
    auto hr = createControl(path);
    if (FAILED(hr)) releaseControl();
    return hr;
}

API Poll(int state, short* connected, BOOL* done) {
    if (state < 0) {
        verified = false;
        TRY(client->Disconnect());
    }
    MSG m;
    while (PeekMessageW(&m, nullptr, 0, 0, PM_REMOVE)) {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    TRY(client->get_Connected(connected));
    if (state == 1 && *connected == 1) verified = true;
    *done = finished;
    return S_OK;
}

API Stop() {
    ExtendedDisconnectReasonCode reason{};
    auto hr = client->get_ExtendedDisconnectReason(&reason);
    record("extended_disconnect", hr, reason);
    releaseControl();
    return completed && finished ? S_OK : E_UNEXPECTED;
}

// WTS server reads on a dynamic channel include CHANNEL_PDU_HEADER.
// The child will not invoke WebAuthn without a live echo from this probe.
namespace {
struct Control {
    HANDLE handle = WTSVirtualChannelOpenEx(WTS_CURRENT_SESSION, control, WTS_CHANNEL_OPTION_DYNAMIC);
    ~Control() { if (handle) WTSVirtualChannelClose(handle); }

    HRESULT echo() {
        ULONG written = 0, count = 0;
        char data[64]{};
        if (!WTSVirtualChannelWrite(handle, const_cast<char*>(marker), sizeof(marker), &written)
            || !WTSVirtualChannelRead(handle, 1500, data, sizeof(data), &count)) {
            return HRESULT_FROM_WIN32(GetLastError());
        }
        record("control_read", S_OK, count);
        return written == sizeof(marker) && count == 8 + sizeof(marker)
            && !memcmp(data + 8, marker, sizeof(marker)) ? S_OK : E_UNEXPECTED;
    }
};
}

API Child(int cancel) {
    Control peer;
    if (!peer.handle) return HRESULT_FROM_WIN32(GetLastError());
    TRY(peer.echo());
    auto lib = LoadLibraryExW(L"webauthn.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (!lib) return HRESULT_FROM_WIN32(GetLastError());
#define BIND(fn) auto fn = reinterpret_cast<decltype(&::WebAuthN##fn)>(GetProcAddress(lib,"WebAuthN" #fn)); \
    if (!fn) return E_NOINTERFACE
    BIND(GetApiVersionNumber);
    BIND(IsUserVerifyingPlatformAuthenticatorAvailable);
    BIND(GetCancellationId);
    BIND(CancelCurrentOperation);
    BIND(AuthenticatorGetAssertion);
    BIND(FreeAssertion);
    LARGE_INTEGER freq;
    QueryPerformanceFrequency(&freq);
    record("qpc_hz", S_OK, static_cast<ULONG>(freq.QuadPart));
    record("version_start");
    auto version = GetApiVersionNumber();
    record("version_end", S_OK, version);
    if (version != 3) return E_UNEXPECTED;
    TRY(peer.echo());
    BOOL available = FALSE;
    record("iuvpaa_start");
    auto hr = IsUserVerifyingPlatformAuthenticatorAvailable(&available);
    record("iuvpaa_end", hr, available);
    if (hr != S_OK || available) return E_UNEXPECTED;
    TRY(peer.echo());
    GUID id{};
    TRY(GetCancellationId(&id));
    // The only ceremony is a negative assertion for a reserved, nonexistent
    // RP and one nonexistent credential. Never create or enumerate passkeys.
    auto hwnd = CreateWindowExW(0, L"STATIC", L"Gate 0", WS_POPUP, 0, 0, 1, 1,
                                nullptr, nullptr, GetModuleHandleW(nullptr), nullptr);
    if (!hwnd) return HRESULT_FROM_WIN32(GetLastError());
    WEBAUTHN_CLIENT_DATA data{WEBAUTHN_CLIENT_DATA_CURRENT_VERSION, sizeof(challenge)-1,
        reinterpret_cast<BYTE*>(const_cast<char*>(challenge)), WEBAUTHN_HASH_ALGORITHM_SHA_256};
    WEBAUTHN_CREDENTIAL credential{WEBAUTHN_CREDENTIAL_CURRENT_VERSION, sizeof(dummy)-1,
        reinterpret_cast<BYTE*>(const_cast<char*>(dummy)), WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY};
    WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS options{};
    options.dwVersion = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_3;
    options.dwTimeoutMilliseconds = 2500;
    options.CredentialList = {1, &credential};
    options.pCancellationId = &id;
    options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_CROSS_PLATFORM;
    PWEBAUTHN_ASSERTION assertion = nullptr;
    std::atomic<bool> complete = false;
    HRESULT cancelResult = E_PENDING;
    std::thread deadline([&]{
        Sleep(850);
        if (!complete) {
            record("cancel_start");
            cancelResult = CancelCurrentOperation(&id);
            record("cancel_end", cancelResult);
        }
    });
    record("assertion_start");
    hr = AuthenticatorGetAssertion(hwnd, L"gate0.invalid", &data, &options, &assertion);
    complete = true;
    record("assertion_end", hr, assertion != nullptr);
    if (assertion) FreeAssertion(assertion);
    deadline.join();
    DestroyWindow(hwnd);
    ULONG written;
    char done[] = "done";
    if (!WTSVirtualChannelWrite(peer.handle, done, 4, &written)) return HRESULT_FROM_WIN32(GetLastError());
    bool expected = cancel ? (hr == NTE_USER_CANCELLED && cancelResult == S_OK)
                           : (hr == HRESULT_FROM_WIN32(ERROR_PIPE_NOT_CONNECTED) && cancelResult == E_PENDING);
    return expected && !assertion && written == 4 ? S_OK : E_UNEXPECTED;
}
