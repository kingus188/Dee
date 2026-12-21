import { createElement, memo, useMemo, type ReactNode } from "react";
import MarkdownIt, { type Token } from "markdown-it";
import { CodeBlock } from "./CodeBlock.js";
import { localFilePath, type OpenLocalFile } from "./local-files.js";
import { openLocalFileLink } from "./open-local-file.js";

const markdown = new MarkdownIt({ html: false, breaks: true, linkify: true }).disable(["image"]);
markdown.validateLink = url => /^https?:\/\//i.test(url);
const localMarkdown = new MarkdownIt({ html: false, breaks: true, linkify: true }).disable(["image"]);
localMarkdown.validateLink = url => markdown.validateLink(url) || !!localFilePath(url, true);
const Inline = memo(function Inline({ html, openFile }: { html: string; openFile?: OpenLocalFile }) {
  return <span onClick={event => openLocalFileLink(event, openFile)} dangerouslySetInnerHTML={{ __html: html }} />;
});

/** Stable component positions keep completed code blocks mounted as streaming text grows. */
export const MarkdownContent = memo(function MarkdownContent({ text, streaming = false, openFile }: { text: string; streaming?: boolean; openFile?: OpenLocalFile }) {
  const parser = openFile ? localMarkdown : markdown;
  const tokens = useMemo(() => parser.parse(text, {}), [text, parser]);
  const lastContentIndex = tokens.findLastIndex(token => token.nesting !== -1);
  let cursor = 0;
  function children(): ReactNode[] {
    const nodes: ReactNode[] = [];
    while (cursor < tokens.length) {
      const index = cursor++, token: Token = tokens[index];
      if (token.nesting === -1) break;
      if (token.type === "fence" || token.type === "code_block") {
        const source = token.content.replace(/\n$/, "");
        const language = token.info.trim().split(/\s+/)[0] || "text";
        nodes.push(<CodeBlock key={index} source={source} language={language} streaming={streaming && index === lastContentIndex} />);
      } else if (token.type === "inline") {
        let linkDepth = 0;
        const inline: Token[] = [];
        const fileLink = (path: string, content: Token[], key: Token) => {
          inline.push({ ...key, type: "link_open", tag: "a", nesting: 1, content: "", attrs: [["href", "#"], ["data-local-file", path], ["title", "用默认软件打开"]] }, ...content, { ...key, type: "link_close", tag: "a", nesting: -1, content: "", attrs: null });
        };
        for (const child of token.children ?? []) {
          if (child.type === "link_open") {
            linkDepth++;
            const href = child.attrs?.find(([name]) => name === "href")?.[1] ?? "";
            const path = openFile && localFilePath(href, true);
            inline.push({ ...child, attrs: path ? [["href", "#"], ["data-local-file", path], ["title", "用默认软件打开"]] : [...(child.attrs ?? []), ["target", "_blank"], ["rel", "noopener noreferrer"]] });
          } else if (child.type === "link_close") { linkDepth--; inline.push(child); }
          else if (openFile && !linkDepth && child.type === "code_inline" && localFilePath(child.content)) fileLink(localFilePath(child.content)!, [child], child);
          else if (openFile && !linkDepth && child.type === "text") {
            // Preserve document paths with spaces; unquoted folder names end at a prose delimiter.
            const pattern = /(?<![\w/\\:])(?:file:\/\/\/|[a-z]:[\\/]|~\/|\/|\.\.?\/|[\p{L}\p{N}_-]+[\\/])(?:[^\r\n<>`"|，。；！？]*?\.[a-z\d]{1,12}(?=$|[\s)\]，。；！？])|[^\s<>`"|()\[\],;!?，。；！？：]*?(?=[.,;!?]?(?:\s|$)|[)\]，。；！？]))/giu;
            let start = 0;
            for (const match of child.content.matchAll(pattern)) {
              const path = localFilePath(match[0]);
              if (!path) continue;
              inline.push({ ...child, content: child.content.slice(start, match.index) });
              fileLink(path, [{ ...child, content: match[0] }], child);
              start = match.index + match[0].length;
            }
            inline.push({ ...child, content: child.content.slice(start) });
          } else inline.push(child);
        }
        nodes.push(<Inline key={index} html={parser.renderer.renderInline(inline, parser.options, {})} openFile={openFile} />);
      } else if (token.nesting === 1) {
        const inner = children();
        const tag = /^h[1-6]$/.test(token.tag) ? `h${Math.min(6, Number(token.tag[1]) + 2)}` : token.tag;
        const props: Record<string, unknown> = { key: index };
        // Attributes are produced by MarkdownIt, never copied from model-authored HTML.
        for (const [name, value] of token.attrs ?? []) {
          if (name === "start") props.start = Number(value);
          if (name === "style") props.style = { textAlign: value.replace("text-align:", "") };
        }
        nodes.push(token.hidden ? <span key={index}>{inner}</span> : createElement(tag, props, inner));
      } else if (token.tag === "hr") nodes.push(<hr key={index} />);
    }
    return nodes;
  }
  return <>{children()}</>;
});
