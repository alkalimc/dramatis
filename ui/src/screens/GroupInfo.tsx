import { useConfirm } from "../ui/ayu/Confirmation";
import { ActionRow, Button } from "../ui/ayu";
import { useId, useState } from "react";
import type { PersonRef } from "../api";
import { useT, useUserName } from "../i18n";
import { groupTitle } from "../lib/chats";
import { readAvatar } from "../lib/image";
import { useActions, useApi, useDispatch, useStore } from "../store";
import { ChannelAvatar, HOST_ID, UserAvatar } from "../ui/Avatar";
import { Dialog } from "../ui/Dialog";
import { Icon } from "../ui/Icon";
import { ModeSwitch } from "../ui/ModeSwitch";
import { PeopleList, personEntry } from "./PeopleList";
import { PersonPicker } from "./PersonPicker";
import { PictureButtons } from "./Profile";

/** The right-hand panel of a group: picture, name, mode, what it is about, who is in it. */
export function GroupInfo({ id }: { id: string }) {
  const confirmAction = useConfirm();
  const t = useT();
  const api = useApi();
  const actions = useActions();
  const dispatch = useDispatch();
  const nameId = useId();
  const me = useUserName();
  // A group nobody has spoken in yet is not in the list; the row made when it was opened stands in.
  const group = useStore((s) => s.channels.find((c) => c.id === id) ?? (s.temp?.id === id ? s.temp : undefined));
  const roster = useStore((s) => s.roster);
  const [editing, setEditing] = useState(false);
  const [adding, setAdding] = useState(false);
  const [draft, setDraft] = useState("");
  const [describing, setDescribing] = useState(false);
  const [about, setAbout] = useState("");
  const aboutId = useId();

  if (!group) return <p className="muted drawer-body">{t("app.loading")}</p>;
  const modeOf = new Map((roster?.groups ?? []).flatMap((g) => g.rows).map((r) => [r.person.id, r.mode] as const));
  const title = groupTitle(group, t, me);
  const named = Boolean(group.name?.trim());

  const save = async () => {
    setEditing(false);
    // Emptied: back to the names of the members.
    await actions.rename(id, draft.trim() || null);
  };
  const saveAbout = async () => {
    setDescribing(false);
    // Blank clears it.
    if (about.trim() === (group.topic ?? "").trim()) return;
    await actions.setTopic(id, about.trim() || null);
  };
  const put = async (p: PersonRef) => {
    if ((await actions.attempt(api.commands.addMembers(id, [p.id]))) === undefined) return;
    await actions.refreshChannels();
  };
  const takeOut = async (p: PersonRef) => {
    if (!await confirmAction(t("group.members.remove", { name: p.name }), t("group.members.remove.confirm", { name: p.name }))) return;
    if ((await actions.attempt(api.commands.removeMember(id, p.id))) === undefined) return;
    await actions.refreshChannels();
  };

  return (
    <div className="drawer-body info-panel">
      <header className="info-head">
        <ChannelAvatar channel={group} size="xl" />
        {editing ? (
          <form
            className="row rename"
            onSubmit={(e) => {
              e.preventDefault();
              void save();
            }}
          >
            <label htmlFor={nameId} className="sr-only">
              {t("group.rename")}
            </label>
            <input id={nameId} value={draft} autoFocus placeholder={groupTitle({ ...group, name: null } as typeof group, t, me)} onChange={(e) => setDraft(e.target.value)} onKeyDown={(e) => e.key === "Escape" && setEditing(false)} />
            <Button type="submit">{t("you.save")}</Button>
          </form>
        ) : (
          <h2 className="info-name">
            {title}{" "}
            <button
              type="button"
              className="round small"
              aria-label={t("group.rename")}
              title={t("group.rename")}
              onClick={() => {
                setDraft(named ? title : "");
                setEditing(true);
              }}
            >
              <Icon name="pencil" size={16} />
            </button>
          </h2>
        )}
        {/* The user is one of the members, and counts. */}
        <p className="muted">{t("group.members.count", { count: group.participants.length + 1 })}</p>
        <PictureButtons onPick={async (f) => actions.setChannelAvatar(id, await readAvatar(f))} onClear={() => void actions.setChannelAvatar(id, null)} clearable={Boolean(group.avatar)} />
      </header>

      <section className="info-section">
        <h3>{t("group.mode")}</h3>
        <ModeSwitch kind="group" mode={group.mode} hints="all" label={t("mode.label.group")} onChange={(m) => actions.setMode({ kind: "channel", id }, m)} />
      </section>

      <section className="info-section">
        <h3>
          {t("group.description")}{" "}
          {!describing && (
            <button
              type="button"
              className="round small"
              aria-label={t("group.description.edit")}
              title={t("group.description.edit")}
              onClick={() => {
                setAbout(group.topic ?? "");
                setDescribing(true);
              }}
            >
              <Icon name="pencil" size={16} />
            </button>
          )}
        </h3>
        {describing ? (
          <form
            className="about-form"
            onSubmit={(e) => {
              e.preventDefault();
              void saveAbout();
            }}
          >
            <label htmlFor={aboutId} className="sr-only">
              {t("group.description.edit")}
            </label>
            <textarea
              id={aboutId}
              rows={3}
              autoFocus
              value={about}
              placeholder={t("group.description.placeholder")}
              onChange={(e) => setAbout(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Escape") {
                  e.stopPropagation();
                  setDescribing(false);
                } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                  e.preventDefault();
                  void saveAbout();
                }
              }}
            />
            <ActionRow>
              <Button variant="secondary" onClick={() => setDescribing(false)}>
                {t("group.cancel")}
              </Button>
              <Button type="submit">{t("you.save")}</Button>
            </ActionRow>
          </form>
        ) : group.topic?.trim() ? (
          <p>{group.topic}</p>
        ) : (
          <p className="muted">{t("group.description.empty")}</p>
        )}
      </section>

      <section className="info-section">
        <h3>{t("group.members")}</h3>
        {/* The user comes first and cannot be taken out. */}
        <PeopleList
          bare
          label={t("group.members")}
          empty=""
          entries={[
            { key: "you", name: me, avatar: <UserAvatar size="m" />, secondary: t("group.members.you") },
            ...group.participants.map((p) =>
              personEntry(p, {
                secondary: modeOf.get(p.id) ? t(`mode.${modeOf.get(p.id)!}`) : undefined,
                trailing:
                  group.participants.length > 1 ? (
                    <button type="button" className="round small" aria-label={t("group.members.remove", { name: p.name })} title={t("group.members.remove", { name: p.name })} onClick={() => void takeOut(p)}>
                      <Icon name="close" size={16} />
                    </button>
                  ) : undefined,
              }),
            ),
          ]}
          onPick={(e) => {
            if (e.key === "you") dispatch({ type: "profile", mode: "view" });
            else dispatch({ type: "drawer", drawer: e.key === HOST_ID ? { kind: "host" } : { kind: "person", id: e.key } });
          }}
        />
        <Button variant="secondary" onClick={() => setAdding(true)}>
          {t("group.members.add")}
        </Button>
        {adding && (
          <Dialog title={t("group.members.add.title")} onClose={() => setAdding(false)}>
            <PersonPicker
              label={t("group.members.add.search")}
              exclude={group.participants.map((p) => p.id)}
              withHost
              onPick={(p) => {
                setAdding(false);
                void put(p);
              }}
            />
          </Dialog>
        )}
      </section>

    </div>
  );
}
