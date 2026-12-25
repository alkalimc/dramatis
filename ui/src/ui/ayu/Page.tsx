import { useRef, type ReactNode } from "react";
import { BackToTop } from "../BackToTop";

type PageProps = { title: string; summary?: string; className?: string; children: ReactNode };

export function Page({ title, summary, className = "", children }: PageProps) {
  const scroll = useRef<HTMLDivElement>(null);
  return (
    <div className="main page">
      <div ref={scroll} className="page-scroll">
        <div className={`drawer-body page-body ${className}`.trim()}>
          <header className="drawer-head">
            <h2>{title}</h2>
            {summary && <p className="muted">{summary}</p>}
          </header>
          {children}
        </div>
      </div>
      <BackToTop scroller={scroll} />
    </div>
  );
}
