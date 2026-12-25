import { useEffect, useRef, useState, type RefObject } from "react";
import { useT } from "../i18n";
import { prepareAttachment, transferredFiles, type Attachment, type AttachmentError } from "../lib/attachment";
import { insertNewline, isNewlineKey, isSendKey, type SendKey } from "../lib/keys";
import { useApi } from "../store";
import { ActionRow, Button, Card, CardBar, Icon } from "../ui/ayu";
import { sizeText } from "../lib/size";

/** A staged file is local to one keyed composer. Never send from a drop handler. */
export function useAttachment(form: RefObject<HTMLFormElement | null>, box: RefObject<HTMLTextAreaElement | null>, busy: boolean) {
  const { documents } = useApi();
  const [attachment, setAttachment] = useState<Attachment | null>(null);
  const [review, setReview] = useState(false);
  const [error, setError] = useState<AttachmentError | null>(null);
  const [reading, setReading] = useState(false);
  const [dragging, setDragging] = useState(false);
  const generation = useRef(0);
  const wasReviewing = useRef(false);
  useEffect(() => {
    // Run after Dialog restores its trigger, otherwise the paperclip reopens its menu.
    if (wasReviewing.current && !review) box.current?.focus();
    wasReviewing.current = review;
  }, [review, box]);
  const reset = () => {
    generation.current++;
    setReading(false);
    setError(null);
    setReview(false);
    setAttachment(null);
    if (!review) box.current?.focus();
  };

  const stage = async (files: File[], showReview = true) => {
    if (busy || !files.length) return;
    const id = ++generation.current;
    setReading(true);
    setError(null);
    const next = await prepareAttachment(files, documents);
    if (generation.current !== id) return;
    setReading(false);
    if (typeof next === "string") {
      setError(next);
      return;
    }
    setAttachment(next);
    setReview(showReview || next.kind === "document");
    if (!showReview && next.kind === "picture") box.current?.focus();
  };

  useEffect(() => () => { generation.current++; }, []);
  useEffect(() => {
    const target = form.current?.closest<HTMLElement>(".channel") ?? form.current;
    if (!target || review) return;
    const fileDrag = (e: DragEvent) => Array.from(e.dataTransfer?.types ?? []).includes("Files");
    const over = (e: DragEvent) => {
      if (!fileDrag(e)) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = busy ? "none" : "copy";
      if (!busy) setDragging(true);
    };
    const leave = (e: DragEvent) => {
      if (!(e.relatedTarget instanceof Node && target.contains(e.relatedTarget))) setDragging(false);
    };
    const finish = () => setDragging(false);
    const drop = (e: DragEvent) => {
      const files = transferredFiles(e.dataTransfer);
      if (!files.length && !fileDrag(e)) return;
      e.preventDefault();
      finish();
      void stage(files);
    };
    target.addEventListener("dragenter", over);
    target.addEventListener("dragover", over);
    target.addEventListener("dragleave", leave);
    target.addEventListener("drop", drop);
    window.addEventListener("dragend", finish);
    window.addEventListener("drop", finish);
    window.addEventListener("blur", finish);
    return () => {
      target.removeEventListener("dragenter", over);
      target.removeEventListener("dragover", over);
      target.removeEventListener("dragleave", leave);
      target.removeEventListener("drop", drop);
      window.removeEventListener("dragend", finish);
      window.removeEventListener("drop", finish);
      window.removeEventListener("blur", finish);
    };
  }, [busy, documents, form, box, review]);

  return { attachment, review, setReview, stage, reset, reading, error, setError, dragging };
}

type ReviewProps = {
  item: Attachment;
  caption: string;
  onCaption: (value: string) => void;
  upload: { bytes?: number } | null;
  onStop: () => void;
  onCancel: () => void;
  onReplace: () => void;
  onSend: () => void;
  busy: boolean;
  sendKey: SendKey;
  error: string;
  original: boolean;
  onOriginal: (value: boolean) => void;
};

export function AttachmentReview({ upload, onStop, item, caption, onCaption, onCancel, onReplace, onSend, busy, sendKey, error, original, onOriginal }: ReviewProps) {
  const t = useT();
  const { documents, mock } = useApi();
  const title = t(item.kind === "picture" ? "attach.review" : "attach.document");
  const close = () => { if (upload) onStop(); else if (!busy) onCancel(); };
  return (
    <Card title={title} onClose={close} className="attachment-review">
      <CardBar title={title} onClose={close} />
      {item.kind === "picture" && !original ? (
        <img className="review-picture" src={`data:${item.image.mime};base64,${item.image.data_base64}`} alt={t("composer.image.preview")} />
      ) : <Icon name="document" size={44} />}
      <div className="review-details">
        <div className="row">
          <span className="review-name" title={item.file.name}>{item.file.name}</span>
          <span className="muted small">{sizeText(t, Math.ceil(item.file.size / 1024))}</span>
          <Button variant="text" onClick={onReplace} disabled={busy}>{t("attach.replace")}</Button>
        </div>
        {item.kind === "picture" && documents?.accept.includes(item.image.mime) && item.file.size <= documents.maxBytes && (
          <label className="row"><input type="checkbox" checked={original} disabled={busy} onChange={(e) => onOriginal(e.target.checked)} />{t("attach.original")}</label>
        )}
        <textarea aria-label={t("attach.caption")} placeholder={t("attach.caption")} rows={2} value={caption} disabled={busy}
          onChange={(e) => onCaption(e.target.value)}
          onKeyDown={(e) => {
            if (isSendKey(e, sendKey)) {
              e.preventDefault();
              onSend();
            } else if (isNewlineKey(e, sendKey)) {
              e.preventDefault();
              insertNewline(e.currentTarget, onCaption);
            }
          }} />
        {mock && documents && (original || item.kind === "document") && <small className="muted">{t("attach.simulated")}</small>}
        {upload && <progress aria-label={t("attach.uploading")} max={item.file.size} value={upload.bytes} />}
        {error && <p role="alert" className="danger">{error}</p>}
        <ActionRow>
          <Button variant="text" onClick={close} disabled={busy && !upload}>{t(upload ? "attach.stop" : "group.cancel")}</Button>
          <Button onClick={onSend} disabled={busy}><Icon name="send" size={18} />{t("composer.send")}</Button>
        </ActionRow>
      </div>
    </Card>
  );
}
