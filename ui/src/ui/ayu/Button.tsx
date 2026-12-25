import type { ComponentPropsWithRef } from "react";

const variants = {
  primary: "ayu-primary",
  secondary: "ghost",
  danger: "danger",
  text: "text-btn",
} as const;

/** Inline actions share the edges of their message, unlike standalone form buttons. */
export function MessageButton({ className, ...props }: ComponentPropsWithRef<"button">) {
  return <button type="button" {...props} className={["message-button", className].filter(Boolean).join(" ")} />;
}

type Props = ComponentPropsWithRef<"button"> & {
  variant?: keyof typeof variants;
  wide?: boolean;
};

/** Form submission is always explicit, including when a control moves inside a form. */
export function Button({ type = "button", variant = "primary", wide, className, ...props }: Props) {
  const classes = ["ayu-button", variants[variant], wide && "wide", className].filter(Boolean).join(" ");
  return <button type={type} className={classes} {...props} />;
}
