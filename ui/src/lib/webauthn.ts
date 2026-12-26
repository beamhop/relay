/** WebAuthn ↔ JSON, without relying on the browser's own (recent) conversion methods. */
export const b64 = {
  encode: (b: ArrayBuffer) => btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, ""),
  decode: (s: string) => Uint8Array.from(atob(s.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0)),
};
type Json = Record<string, any>;
const ids = (l?: Json[]) => l?.map((c) => ({ ...c, id: b64.decode(c.id) })) as PublicKeyCredentialDescriptor[] | undefined;

export const supported = () => "PublicKeyCredential" in window;

export async function create(o: Json): Promise<Json> {
  const publicKey = { ...o, challenge: b64.decode(o.challenge), user: { ...o.user, id: b64.decode(o.user.id) }, excludeCredentials: ids(o.excludeCredentials) };
  const c = (await navigator.credentials.create({ publicKey: publicKey as unknown as PublicKeyCredentialCreationOptions })) as PublicKeyCredential;
  const r = c.response as AuthenticatorAttestationResponse;
  return common(c, {
    clientDataJSON: b64.encode(r.clientDataJSON),
    attestationObject: b64.encode(r.attestationObject),
    transports: r.getTransports?.() ?? [],
  });
}
export async function authenticate(o: Json): Promise<Json> {
  const publicKey = { ...o, challenge: b64.decode(o.challenge), allowCredentials: ids(o.allowCredentials) };
  const c = (await navigator.credentials.get({ publicKey: publicKey as unknown as PublicKeyCredentialRequestOptions })) as PublicKeyCredential;
  const r = c.response as AuthenticatorAssertionResponse;
  return common(c, {
    clientDataJSON: b64.encode(r.clientDataJSON),
    authenticatorData: b64.encode(r.authenticatorData),
    signature: b64.encode(r.signature),
    userHandle: r.userHandle ? b64.encode(r.userHandle) : undefined,
  });
}
const common = (c: PublicKeyCredential, response: Json): Json => ({
  id: c.id, rawId: b64.encode(c.rawId), type: c.type, response, clientExtensionResults: c.getClientExtensionResults(),
  authenticatorAttachment: c.authenticatorAttachment ?? undefined,
});
