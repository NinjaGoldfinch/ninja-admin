import { describe, expect, test } from "vitest";
import {
	assertionJson,
	attestationJson,
	decodeB64url,
	encodeB64url,
	toCreationOptions,
	toRequestOptions,
} from "./webauthn";

const buf = (...n: number[]) => new Uint8Array(n).buffer;
const bytes = (b: ArrayBuffer | ArrayBufferView) => [
	...new Uint8Array(ArrayBuffer.isView(b) ? b.buffer : b),
];

describe("base64url", () => {
	test.each([
		[[], ""],
		[[1], "AQ"],
		[[1, 2], "AQI"],
		[[1, 2, 3], "AQID"],
		[[1, 2, 3, 4], "AQIDBA"],
		[[1, 2, 3, 4, 5], "AQIDBAU"],
		[[1, 2, 3, 4, 5, 6], "AQIDBAUG"],
		[[251, 255, 190], "-_--"],
	])("round trip %j", (input, text) => {
		expect(encodeB64url(new Uint8Array(input))).toBe(text);
		expect([...decodeB64url(text)]).toEqual(input);
	});

	test("encode takes an ArrayBuffer and a view with an offset", () => {
		expect(encodeB64url(buf(1, 2))).toBe("AQI");
		expect(encodeB64url(new Uint8Array([9, 1, 2, 9]).subarray(1, 3))).toBe(
			"AQI",
		);
	});

	test.each([
		"AQ==",
		"A+/_",
		"AQ I",
		"AQI\n",
		"A",
		"AQIDB",
		"AR",
		"AQJ",
		"é",
		"AQ=",
	])("refuses %j with a fixed message", (text) => {
		expect(() => decodeB64url(text)).toThrow(new Error("not base64url"));
	});
});

const creation = {
	rp: { id: "hub.example", name: "ninja-admin" },
	user: { id: "AQID", name: "owner", displayName: "owner" },
	challenge: "AQI",
	pubKeyCredParams: [{ type: "public-key", alg: -7 }],
	authenticatorSelection: {
		residentKey: "required",
		requireResidentKey: true,
		userVerification: "required",
	},
	attestation: "none",
	excludeCredentials: [{ type: "public-key", id: "AQ" }],
	timeout: 120000,
};

describe("options", () => {
	test("creation options become bytes", () => {
		const o = toCreationOptions(creation);
		expect(bytes(o.user.id)).toEqual([1, 2, 3]);
		expect(bytes(o.challenge as ArrayBuffer)).toEqual([1, 2]);
		expect(o.rp).toEqual({ id: "hub.example", name: "ninja-admin" });
		expect(o.pubKeyCredParams).toEqual([{ type: "public-key", alg: -7 }]);
		expect(o.authenticatorSelection).toEqual({
			residentKey: "required",
			requireResidentKey: true,
			userVerification: "required",
		});
		expect(o.attestation).toBe("none");
		expect(
			o.excludeCredentials?.map((c) => bytes(c.id as ArrayBuffer)),
		).toEqual([[1]]);
		expect(o.timeout).toBe(120000);
	});

	test("request options", () => {
		const o = toRequestOptions({
			challenge: "AQID",
			rpId: "hub.example",
			userVerification: "required",
			allowCredentials: [{ type: "public-key", id: "AQI" }],
			timeout: 5,
		});
		expect(bytes(o.challenge as ArrayBuffer)).toEqual([1, 2, 3]);
		expect(o.rpId).toBe("hub.example");
		expect(o.userVerification).toBe("required");
		expect(o.allowCredentials).toHaveLength(1);
		expect(
			toRequestOptions({ challenge: "AQ", allowCredentials: [] })
				.allowCredentials,
		).toEqual([]);
	});

	test("wrong shapes are refused with a fixed message", () => {
		const bad = new Error("bad options");
		for (const v of [
			null,
			"x",
			{},
			{ ...creation, challenge: "A+==" },
			{ ...creation, challenge: 5 },
			{ ...creation, rp: null },
			{ ...creation, user: { ...creation.user, id: "A" } },
			{ ...creation, pubKeyCredParams: [{ type: "x", alg: -7 }] },
			{ ...creation, pubKeyCredParams: "no" },
			{ ...creation, excludeCredentials: [{ type: "public-key" }] },
			{ ...creation, timeout: "soon" },
		]) {
			expect(() => toCreationOptions(v)).toThrow(bad);
		}
		expect(() => toRequestOptions({ challenge: "!!" })).toThrow(bad);
		expect(() =>
			toRequestOptions({ challenge: "AQ", allowCredentials: [{}] }),
		).toThrow(bad);
	});
});

describe("results", () => {
	test("attestation becomes base64url JSON", () => {
		expect(
			attestationJson({
				id: "abc",
				rawId: buf(1, 2, 3),
				type: "public-key",
				response: {
					clientDataJSON: buf(1),
					attestationObject: new Uint8Array([1, 2]),
				},
			}),
		).toEqual({
			id: "abc",
			rawId: "AQID",
			type: "public-key",
			response: { clientDataJSON: "AQ", attestationObject: "AQI" },
		});
	});

	test("assertion leaves a null userHandle out", () => {
		const base = {
			id: "abc",
			rawId: buf(1),
			type: "public-key",
			response: {
				clientDataJSON: buf(1),
				authenticatorData: buf(1, 2),
				signature: buf(1, 2, 3),
				userHandle: null,
			},
		};
		const a = assertionJson(base);
		expect(a?.response).toEqual({
			clientDataJSON: "AQ",
			authenticatorData: "AQI",
			signature: "AQID",
		});
		expect("userHandle" in (a?.response ?? {})).toBe(false);
		const b = assertionJson({
			...base,
			response: { ...base.response, userHandle: buf(7) },
		});
		expect(b?.response.userHandle).toBe("Bw");
	});

	test("wrong shapes give null", () => {
		expect(attestationJson(null)).toBeNull();
		expect(
			attestationJson({
				id: "a",
				rawId: buf(1),
				type: "public-key",
				response: {},
			}),
		).toBeNull();
		expect(assertionJson({ id: 1 })).toBeNull();
		expect(
			assertionJson({
				id: "a",
				rawId: buf(1),
				type: "x",
				response: {
					clientDataJSON: buf(1),
					authenticatorData: buf(1),
					signature: buf(1),
				},
			}),
		).toBeNull();
	});
});
