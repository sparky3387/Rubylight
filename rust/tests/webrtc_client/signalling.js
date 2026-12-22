// Protocol v2 signalling for the WebRTC test client, in Node and the browser.
// JSON over a WebSocket, every message with "version":2 and a "type"
// (Monlight-Tizen-WebRtc-Client docs/protocol.md at the pin in
// docs/webrtc-design.md). Plain JS: no dependencies, no build.
(function (root) {
  const encoder = new TextEncoder();
  const hex = bytes => Array.from(new Uint8Array(bytes), b => b.toString(16).padStart(2, '0')).join('');

  // HMAC-SHA256(secret bytes, "moonlight-webrtc-tv-auth-v1:" + nonce hex), as
  // hex; the secret is the 64 hex digits the host issued, decoded.
  async function proof(secret, nonce) {
    const bytes = Uint8Array.from(secret.match(/../g), pair => parseInt(pair, 16));
    const key = await crypto.subtle.importKey('raw', bytes, {name: 'HMAC', hash: 'SHA-256'}, false, ['sign']);
    return hex(await crypto.subtle.sign('HMAC', key, encoder.encode('moonlight-webrtc-tv-auth-v1:' + nonce)));
  }

  // The sealed pairing reply's parameters, mirroring butterpollo_crypto::pairing_seal
  // and rust/web/src/lib/webrtc/play.ts: keep all three in step. The host seals
  // {clientId, clientSecret} to this attempt's ephemeral P-256 key (HKDF-SHA256 +
  // AES-256-GCM); the blob is hostPublicKey(65) || nonce(12) || ciphertext+tag, hex,
  // and the AAD is `label:clientId:connectionNonce`.
  const PAIRING_SEAL_SALT = 'moonlight-webrtc-tv-pairing-seal-salt-v1';
  const PAIRING_SEAL_INFO = 'moonlight-webrtc-tv-pairing-seal-v1';
  const PAIRING_SEAL_AAD_LABEL = 'moonlight-webrtc-tv-pairing-sealed-v1';

  function hexBytes(text) {
    if (typeof text !== 'string' || text.length % 2 || !/^[0-9a-f]*$/i.test(text)) return null;
    return Uint8Array.from(text.match(/../g) || [], pair => parseInt(pair, 16));
  }

  // This attempt's ephemeral P-256 keypair, or null where WebCrypto is unavailable.
  // unseal rejects with code 'pairing-sealed' on any mismatch (wrong key, client,
  // connection nonce, or a tampered blob).
  async function pairingEphemeral() {
    const subtle = globalThis.crypto?.subtle;
    if (!subtle?.generateKey) return null;
    try {
      const keys = await subtle.generateKey({name: 'ECDH', namedCurve: 'P-256'}, false, ['deriveBits']);
      const raw = new Uint8Array(await subtle.exportKey('raw', keys.publicKey));
      if (raw.length !== 65) return null;
      return {
        publicKeyHex: hex(raw),
        async unseal(clientId, nonce, sealedHex) {
          const fail = () => { throw Object.assign(new Error('pairing-sealed: the host sealed pairing reply could not be opened'), {code: 'pairing-sealed'}); };
          try {
            const blob = hexBytes(sealedHex);
            if (!blob || blob.length <= 65 + 12 + 16) fail();
            const hostPublic = await subtle.importKey('raw', blob.slice(0, 65), {name: 'ECDH', namedCurve: 'P-256'}, false, []);
            const shared = await subtle.deriveBits({name: 'ECDH', public: hostPublic}, keys.privateKey, 256);
            const base = await subtle.importKey('raw', shared, {name: 'HKDF'}, false, ['deriveBits']);
            const keyBytes = await subtle.deriveBits({name: 'HKDF', hash: 'SHA-256', salt: encoder.encode(PAIRING_SEAL_SALT), info: encoder.encode(PAIRING_SEAL_INFO)}, base, 256);
            const aes = await subtle.importKey('raw', keyBytes, {name: 'AES-GCM'}, false, ['decrypt']);
            const plain = await subtle.decrypt({name: 'AES-GCM', iv: blob.slice(65, 77), additionalData: encoder.encode(`${PAIRING_SEAL_AAD_LABEL}:${clientId}:${nonce}`)}, aes, blob.slice(77));
            const value = JSON.parse(new TextDecoder().decode(plain));
            if (value.clientId !== clientId || !/^[0-9a-f]{64}$/.test(value.clientSecret || '')) fail();
            return {clientId, secret: value.clientSecret};
          } catch (error) {
            if (error?.code === 'pairing-sealed') throw error;
            fail();
          }
        },
      };
    } catch {
      return null;
    }
  }

  class Signalling {
    constructor(url) { this.url = url; this.queue = []; this.waiters = []; this.log = []; this.closed = false; this.listeners = []; }

    open() {
      return new Promise((resolve, reject) => {
        const ws = this.ws = new WebSocket(this.url);
        ws.onopen = () => resolve(this);
        ws.onerror = () => reject(new Error('cannot connect to ' + this.url));
        ws.onclose = () => { this.closed = true; this.flush(); };
        ws.onmessage = event => {
          const message = JSON.parse(event.data);
          this.log.push({at: Date.now(), message: message.type});
          for (const listener of this.listeners) listener(message);
          this.queue.push(message); this.flush();
        };
      });
    }
    send(type, fields = {}) { this.ws.send(JSON.stringify({version: 2, type, ...fields})); }
    close() { try { this.ws.close(); } catch {} }
    on(listener) { this.listeners.push(listener); }

    flush() {
      for (const waiter of this.waiters.slice()) {
        const index = this.queue.findIndex(waiter.match);
        if (index >= 0) { this.waiters.splice(this.waiters.indexOf(waiter), 1); clearTimeout(waiter.timer); waiter.resolve(this.queue.splice(index, 1)[0]); }
        else if (this.closed) { this.waiters.splice(this.waiters.indexOf(waiter), 1); clearTimeout(waiter.timer); waiter.reject(new Error(`the connection closed while waiting for ${waiter.what}`)); }
      }
    }
    // The next message of `type` (or, if it is an array, any of them);
    // an `error` message rejects when it is not itself wanted.
    expect(type, timeout = 15000) {
      const types = Array.isArray(type) ? type : [type];
      const match = m => types.includes(m.type) || m.type === 'error';
      return new Promise((resolve, reject) => {
        const waiter = {match, what: types.join('/'), reject, resolve: message => {
          if (message.type === 'error' && !types.includes('error')) reject(Object.assign(new Error(`${message.code}: ${message.message}`), {code: message.code, reply: message}));
          else resolve(message);
        }};
        waiter.timer = setTimeout(() => { this.waiters.splice(this.waiters.indexOf(waiter), 1); reject(new Error(`timed out waiting for ${waiter.what}`)); }, timeout);
        this.waiters.push(waiter); this.flush();
      });
    }

    async authRequired() { const m = await this.expect('auth-required'); this.nonce = m.nonce; return m; }
    // Signs in and returns {gateway, capabilities}.
    async authenticate(clientId, secret) {
      await this.authRequired();
      this.send('authenticate', {clientId, proof: await proof(secret, this.nonce)});
      await this.expect('authenticated');
      const gateway = await this.expect('gateway-status');
      const capabilities = await this.expect('capabilities');
      return {gateway, capabilities};
    }
    // Asks to pair with `pin`; resolves with the `paired` message once the
    // console approves it. `approve` runs after the request is sent. The
    // request carries an ephemeral public key when WebCrypto is available and
    // the reply's secret then arrives sealed: it is unsealed here and put back
    // on the message as `clientSecret`, so callers read the same fields either
    // way. A reply that will not open rejects with code 'pairing-sealed'; it
    // never falls back to a plain secret.
    async pair(pin, clientName, approve) {
      await this.authRequired();
      const ephemeral = await pairingEphemeral();
      this.send('request-pairing', {pin, clientName, ...(ephemeral ? {pairingPublicKey: ephemeral.publicKeyHex} : {})});
      const outcome = this.expect('paired', 30000);
      if (approve) await approve();
      const paired = await outcome;
      if (ephemeral) {
        if (typeof paired.pairedSealed !== 'string') throw Object.assign(new Error('pairing-sealed: the host did not seal the pairing reply'), {code: 'pairing-sealed'});
        const credentials = await ephemeral.unseal(paired.clientId, this.nonce, paired.pairedSealed);
        paired.clientId = credentials.clientId;
        paired.clientSecret = credentials.secret;
      } else if (typeof paired.pairedSealed === 'string') {
        throw Object.assign(new Error('pairing-sealed: the host sealed the pairing reply but this client has no ephemeral key'), {code: 'pairing-sealed'});
      }
      return paired;
    }
    async apps() { this.send('get-apps'); return (await this.expect('apps')).apps; }
    async artwork(appId) { this.send('get-app-artwork', {appId}); return this.expect('app-artwork'); }
  }

  const api = {Signalling, proof, hex, pairingEphemeral};
  if (typeof module !== 'undefined' && module.exports) module.exports = api; else root.RlSignalling = api;
})(typeof globalThis !== 'undefined' ? globalThis : this);
