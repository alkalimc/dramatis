import type { ComponentPropsWithRef } from "react";

const variants = {
  primary: "ayu-primary",
  secondary: "ghost",
  danger: "danger",
  text: "text-btn",
} as const;

type Props = ComponentPropsWithRef<"button"> & {
  variant?: keyof typeof variants;
  wide?: boolean;
};

/** Form submission is always explicit, including when a control moves inside a form. */
export function Button({ type = "button", variant = "primary", wide, className, ...props }: Props) {
  const classes = ["ayu-button", variants[variant], wide && "wide", className].filter(Boolean).join(" ");
  return <button type={type} className={classes} {...props} />;
}
