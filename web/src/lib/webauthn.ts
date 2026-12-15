// Pure conversions between the hub's JSON (bytes as base64url with no
// padding) and what navigator.credentials takes and returns. No network, no
// navigator and no document: the DOM types are used as types only.
// Every error is a fixed text and never holds a part of the input.

const ALPHABET =
	"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

// Mirrors crates/hub/src/base64.rs: URL alphabet, no padding, a length of 1
// mod 4 is refused, and the unused low bits must be zero.
export function decodeB64url(text: string): Uint8Array<ArrayBuffer> {
	const bad = () => new Error("not base64url");
	if (typeof text !== "string" || text.length % 4 === 1) throw bad();
	const out = new Uint8Array(Math.floor((text.length * 3) / 4));
	let acc = 0;
	let bits = 0;
	let at = 0;
	for (let i = 0; i < text.length; i++) {
		const v = ALPHABET.indexOf(text[i]);
		if (v < 0) throw bad();
		acc = ((acc << 6) | v) & 0xffff;
		bits += 6;
		if (bits >= 8) {
			bits -= 8;
			out[at++] = (acc >> bits) & 0xff;
			acc &= (1 << bits) - 1;
		}
	}
	if (acc !== 0) throw bad();
	return out;
}

export function encodeB64url(bytes: ArrayBuffer | ArrayBufferView): string {
	const u8 = ArrayBuffer.isView(bytes)
		? new Uint8Array(bytes.buffer, bytes.byteOffset, bytes.byteLength)
		: new Uint8Array(bytes);
	let out = "";
	let acc = 0;
	let bits = 0;
	for (const b of u8) {
		acc = (acc << 8) | b;
		bits += 8;
		while (bits >= 6) {
			bits -= 6;
			out += ALPHABET[(acc >> bits) & 63];
		}
		acc &= (1 << bits) - 1;
	}
	if (bits > 0) out += ALPHABET[(acc << (6 - bits)) & 63];
	return out;
}

type Obj = Record<string, unknown>;

const bad = () => new Error("bad options");
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null;
const str = (v: unknown): string => {
	if (typeof v !== "string") throw bad();
	return v;
};
const bytes = (v: unknown): Uint8Array<ArrayBuffer> => {
	try {
		return decodeB64url(str(v));
	} catch {
		throw bad();
	}
};
const obj = (v: unknown): Obj => {
	if (!isObj(v)) throw bad();
	return v;
};
const optNum = (v: unknown): number | undefined => {
	if (v === undefined) return undefined;
	if (typeof v !== "number") throw bad();
	return v;
};
const optStr = (v: unknown): string | undefined =>
	v === undefined ? undefined : str(v);

function descriptors(v: unknown): PublicKeyCredentialDescriptor[] {
	if (!Array.isArray(v)) throw bad();
	return v.map((d) => {
		const o = obj(d);
		if (o.type !== "public-key") throw bad();
		return { type: "public-key", id: bytes(o.id) };
	});
}

export function toCreationOptions(
	json: unknown,
): PublicKeyCredentialCreationOptions {
	const o = obj(json);
	const rp = obj(o.rp);
	const user = obj(o.user);
	if (!Array.isArray(o.pubKeyCredParams)) throw bad();
	const out: PublicKeyCredentialCreationOptions = {
		rp: { id: str(rp.id), name: str(rp.name) },
		user: {
			id: bytes(user.id),
			name: str(user.name),
			displayName: str(user.displayName),
		},
		challenge: bytes(o.challenge),
		pubKeyCredParams: o.pubKeyCredParams.map((p) => {
			const q = obj(p);
			if (q.type !== "public-key" || typeof q.alg !== "number") throw bad();
			return { type: "public-key" as const, alg: q.alg };
		}),
	};
	if (o.authenticatorSelection !== undefined) {
		const s = obj(o.authenticatorSelection);
		out.authenticatorSelection = {
			residentKey: optStr(s.residentKey) as ResidentKeyRequirement | undefined,
			requireResidentKey:
				typeof s.requireResidentKey === "boolean"
					? s.requireResidentKey
					: undefined,
			userVerification: optStr(s.userVerification) as
				| UserVerificationRequirement
				| undefined,
		};
	}
	if (o.attestation !== undefined) {
		out.attestation = str(o.attestation) as AttestationConveyancePreference;
	}
	if (o.excludeCredentials !== undefined) {
		out.excludeCredentials = descriptors(o.excludeCredentials);
	}
	const timeout = optNum(o.timeout);
	if (timeout !== undefined) out.timeout = timeout;
	return out;
}

export function toRequestOptions(
	json: unknown,
): PublicKeyCredentialRequestOptions {
	const o = obj(json);
	const out: PublicKeyCredentialRequestOptions = {
		challenge: bytes(o.challenge),
	};
	if (o.rpId !== undefined) out.rpId = str(o.rpId);
	if (o.userVerification !== undefined) {
		out.userVerification = str(
			o.userVerification,
		) as UserVerificationRequirement;
	}
	if (o.allowCredentials !== undefined) {
		out.allowCredentials = descriptors(o.allowCredentials);
	}
	const timeout = optNum(o.timeout);
	if (timeout !== undefined) out.timeout = timeout;
	return out;
}

const isBuf = (v: unknown): v is ArrayBuffer | ArrayBufferView =>
	v instanceof ArrayBuffer || ArrayBuffer.isView(v);

export type AttestationJson = {
	id: string;
	rawId: string;
	type: "public-key";
	response: { clientDataJSON: string; attestationObject: string };
};

export type AssertionJson = {
	id: string;
	rawId: string;
	type: "public-key";
	response: {
		clientDataJSON: string;
		authenticatorData: string;
		signature: string;
		userHandle?: string;
	};
};

export function attestationJson(cred: unknown): AttestationJson | null {
	if (!isObj(cred) || !isObj(cred.response)) return null;
	const r = cred.response;
	if (
		typeof cred.id !== "string" ||
		cred.type !== "public-key" ||
		!isBuf(cred.rawId) ||
		!isBuf(r.clientDataJSON) ||
		!isBuf(r.attestationObject)
	) {
		return null;
	}
	return {
		id: cred.id,
		rawId: encodeB64url(cred.rawId),
		type: "public-key",
		response: {
			clientDataJSON: encodeB64url(r.clientDataJSON),
			attestationObject: encodeB64url(r.attestationObject),
		},
	};
}

export function assertionJson(cred: unknown): AssertionJson | null {
	if (!isObj(cred) || !isObj(cred.response)) return null;
	const r = cred.response;
	if (
		typeof cred.id !== "string" ||
		cred.type !== "public-key" ||
		!isBuf(cred.rawId) ||
		!isBuf(r.clientDataJSON) ||
		!isBuf(r.authenticatorData) ||
		!isBuf(r.signature) ||
		(r.userHandle != null && !isBuf(r.userHandle))
	) {
		return null;
	}
	const response: AssertionJson["response"] = {
		clientDataJSON: encodeB64url(r.clientDataJSON),
		authenticatorData: encodeB64url(r.authenticatorData),
		signature: encodeB64url(r.signature),
	};
	if (r.userHandle != null) response.userHandle = encodeB64url(r.userHandle);
	return {
		id: cred.id,
		rawId: encodeB64url(cred.rawId),
		type: "public-key",
		response,
	};
}
