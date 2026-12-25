import type { Api, ImagePart } from "../api";
import { readImage } from "./image";

// Keep this in sync with engine/crates/api/src/media.rs (UPLOAD_MAX and image_ext).
export const IMAGE_LIMIT = 8 * 1024 * 1024;
export const IMAGE_ACCEPT = "image/png,image/jpeg,image/webp,image/gif";
export type Attachment =
  | { kind: "picture"; file: File; image: ImagePart }
  | { kind: "document"; file: File };
export type AttachmentError = "unsupported" | "empty" | "large" | "multiple" | "read" | "invalid";

export function transferredFiles(data: DataTransfer | null): File[] {
  if (!data) return [];
  if (data.files?.length) return Array.from(data.files);
  return Array.from(data.items ?? []).flatMap((item) => {
    const file = item.kind === "file" ? item.getAsFile() : null;
    return file ? [file] : [];
  });
}

function pictureMime(base64: string): string | null {
  const bytes = atob(base64.slice(0, 16));
  if (bytes.startsWith("\x89PNG")) return "image/png";
  if (bytes.startsWith("\xff\xd8\xff")) return "image/jpeg";
  if (bytes.startsWith("GIF8")) return "image/gif";
  if (bytes.startsWith("RIFF") && bytes.slice(8, 12) === "WEBP") return "image/webp";
  return null;
}

export async function prepareAttachment(files: File[], documents?: Api["documents"]): Promise<Attachment | AttachmentError> {
  if (files.length !== 1) return "multiple";
  const file = files[0];
  if (!file.size) return "empty";
  if (!IMAGE_ACCEPT.split(",").includes(file.type) && (file.type || !/\.(png|jpe?g|gif|webp)$/i.test(file.name))) {
    if (!documents?.accept.includes(file.type)) return "unsupported";
    return file.size <= documents.maxBytes ? { kind: "document", file } : "large";
  }
  if (file.size > IMAGE_LIMIT) return "large";
  try {
    const image = await readImage(file);
    const mime = pictureMime(image.data_base64);
    return mime ? { kind: "picture", file, image: { ...image, mime } } : "invalid";
  } catch {
    return "read";
  }
}
