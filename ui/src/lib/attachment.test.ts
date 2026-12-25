import { IMAGE_LIMIT, prepareAttachment, transferredFiles } from "./attachment";

test.each([
  ["GIF89a", "image/gif"], ["RIFF1234WEBP", "image/webp"],
  ["\xff\xd8\xff", "image/jpeg"], ["\x89PNG", "image/png"],
])("identify %s from its bytes even without a MIME type", async (signature, mime) => {
  const file = new File([Uint8Array.from(signature, c => c.charCodeAt(0))], "shot.PNG");
  expect(await prepareAttachment([file])).toMatchObject({ kind: "picture", image: { mime } });
});

test("reject invalid, empty and oversized pictures before sending", async () => {
  expect(await prepareAttachment([new File([], "a.png")])).toBe("empty");
  expect(await prepareAttachment([new File(["wrong"], "a.png")])).toBe("invalid");
  expect(await prepareAttachment([new File([new Uint8Array(IMAGE_LIMIT + 1)], "a.png")])).toBe("large");
  expect(transferredFiles(null)).toEqual([]);
});
