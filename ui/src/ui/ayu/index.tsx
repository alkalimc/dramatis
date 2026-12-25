import { useT } from "../../i18n";
import { PanelBar, type BarProps } from "./Primitives";

export { Icon, type IconName } from "../Icon";
export { Dialog } from "../Dialog";
export { ActionRow, FieldNotice, Card, IconButton, SearchField } from "./Primitives";
export { Workspace, type WorkspaceTab } from "./Workspace";
export { Navigation, type Destination } from "./Navigation";
export { Panel, type PanelPages } from "./Panel";
export { Row, Body, Choices, Field, FieldPair, InlineField, Note, Section, SettingsPage } from "./Rows";
export { Switch } from "./Switch";
export { Button, MessageButton } from "./Button";
export { Page } from "./Page";

export function CardBar(props: BarProps) {
  const t = useT();
  return <PanelBar {...props} back={t("chatlist.back")} close={t("drawer.close")} />;
}
