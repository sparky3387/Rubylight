// Run with: node --test rust/tests/webrtc_client/signalling.test.cjs (Windows).
// The sealed pairing reply, acted out from the host side with WebCrypto
// directly: the parameters here mirror butterpollo_crypto::pairing_seal (and
// signalling.js's unseal), so a drift in any copy fails this test.
const assert = require('node:assert/strict');
const {test} = require('node:test');
const {pairingEphemeral, hex} = require('./signalling.js');

const subtle = crypto.subtle;
const encoder = new TextEncoder();
const CLIENT_ID = '00112233445566778899aabbccddeeff';
const NONCE = 'a0a1a2a3a4a5a6a7a8a9aaabacadaeafb0b1b2b3b4b5b6b7b8b9babbbcbdbebf';
const SECRET = '000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f';
const sealed = (error) => error?.code === 'pairing-sealed';

// The host's side: its own ephemeral keypair, ECDH with the client's public
// key, HKDF-SHA256, AES-256-GCM over {clientId, clientSecret}.
async function sealFor(clientPublicHex) {
  const host = await subtle.generateKey({name: 'ECDH', namedCurve: 'P-256'}, false, ['deriveBits']);
  const clientBytes = Uint8Array.from(clientPublicHex.match(/../g), pair => parseInt(pair, 16));
  const clientPublic = await subtle.importKey('raw', clientBytes, {name: 'ECDH', namedCurve: 'P-256'}, false, []);
  const shared = await subtle.deriveBits({name: 'ECDH', public: clientPublic}, host.privateKey, 256);
  const base = await subtle.importKey('raw', shared, {name: 'HKDF'}, false, ['deriveBits']);
  const keyBytes = await subtle.deriveBits(
    {name: 'HKDF', hash: 'SHA-256', salt: encoder.encode('moonlight-webrtc-tv-pairing-seal-salt-v1'), info: encoder.encode('moonlight-webrtc-tv-pairing-seal-v1')},
    base, 256);
  const aes = await subtle.importKey('raw', keyBytes, {name: 'AES-GCM'}, false, ['encrypt']);
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const plaintext = encoder.encode(JSON.stringify({clientId: CLIENT_ID, clientSecret: SECRET}));
  const ciphertext = new Uint8Array(await subtle.encrypt(
    {name: 'AES-GCM', iv, additionalData: encoder.encode(`moonlight-webrtc-tv-pairing-sealed-v1:${CLIENT_ID}:${NONCE}`)},
    aes, plaintext));
  const hostPublic = new Uint8Array(await subtle.exportKey('raw', host.publicKey));
  return hex(Buffer.concat([hostPublic, iv, ciphertext]));
}

test('a sealed pairing reply opens for the client that asked, and no other', async () => {
  const client = await pairingEphemeral();
  assert.ok(client, 'WebCrypto is available');
  assert.equal(client.publicKeyHex.length, 130);
  assert.ok(client.publicKeyHex.startsWith('04'));
  const blob = await sealFor(client.publicKeyHex);
  assert.ok(!blob.includes(SECRET));
  assert.deepEqual(await client.unseal(CLIENT_ID, NONCE, blob), {clientId: CLIENT_ID, secret: SECRET});

  const other = await pairingEphemeral();
  await assert.rejects(other.unseal(CLIENT_ID, NONCE, blob), sealed);

  const wrongNonce = await pairingEphemeral();
  const blob2 = await sealFor(wrongNonce.publicKeyHex);
  await assert.rejects(wrongNonce.unseal(CLIENT_ID, '00'.repeat(32), blob2), sealed);

  const wrongClient = await pairingEphemeral();
  const blob3 = await sealFor(wrongClient.publicKeyHex);
  await assert.rejects(wrongClient.unseal('ffeeddccbbaa99887766554433221100', NONCE, blob3), sealed);

  const tampered = await pairingEphemeral();
  const blob4 = await sealFor(tampered.publicKeyHex);
  const bytes = Buffer.from(blob4, 'hex');
  bytes[bytes.length - 1] ^= 1;
  await assert.rejects(tampered.unseal(CLIENT_ID, NONCE, bytes.toString('hex')), sealed);
  await assert.rejects(tampered.unseal(CLIENT_ID, NONCE, 'garbage'), sealed);
});
