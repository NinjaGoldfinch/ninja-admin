import { expect, test } from "vitest";
import { pageTitle } from "./title";

test("pageTitle adds the section to the product name", () => {
	expect(pageTitle()).toBe("ninja-admin");
	expect(pageTitle("Services")).toBe("Services · ninja-admin");
});
