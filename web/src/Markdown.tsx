import { ErrorBoundary, Show, createSignal, type JSX } from "solid-js"
import { Check, Copy, CodeXml } from "lucide-solid"
import { Marked, type MarkedToken, type Token, type Tokens } from "marked"
import katex from "katex"

const markdown = new Marked({
  gfm: true,
  extensions: [
    {
      name: "formula",
      level: "inline",
      start: (src) => src.search(/\$|\\[([]/),
      tokenizer(src) {
        const found = /^(?:\$\$([\s\S]+?)\$\$|\\\[([\s\S]+?)\\\]|\\\((.+?)\\\)|\$(?!\s)([^\n$]+?)\$(?!\d))/.exec(
          src,
        )
        if (found)
          return {
            type: "formula",
            raw: found[0],
            text: found.slice(1).find(Boolean),
            display: !!(found[1] || found[2]),
          }
      },
    },
  ],
})

export function CopyButton(props: { text: string; label?: string }) {
  const [feedback, setFeedback] = createSignal("")
  async function copy() {
    try {
      await navigator.clipboard.writeText(props.text)
      setFeedback("Copied")
    } catch {
      setFeedback("Copy unavailable")
    }
    setTimeout(() => setFeedback(""), 1800)
  }
  return (
    <button type="button" class="icon whitespace-nowrap" title={props.label || "Copy message"} onClick={copy}>
      <Show when={feedback() === "Copied"} fallback={<Copy size={15} />}>
        <Check size={15} />
      </Show>
      {feedback() || props.label}
    </button>
  )
}

function formula(token: Tokens.Generic) {
  try {
    if (token.text.length > 2000) return token.raw
    // Only KaTeX constructs markup. The model cannot supply HTML, macros
    // shared across expressions, trusted commands, styles or remote assets.
    const math = katex.renderToString(token.text, {
      displayMode: token.display,
      output: "mathml",
      trust: false,
      strict: "error",
      throwOnError: true,
      maxExpand: 250,
      maxSize: 10,
    })
    return <span class={token.display ? "equation" : "inline-math"} innerHTML={math} />
  } catch {
    return token.raw
  }
}

const syntax =
  /("(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|\x60[^\x60\n]*\x60|\/\/[^\n]*|#[^\n]*|\b(?:true|false|null|None|[0-9]+)\b|\b[a-zA-Z_]\w*\b)/g
const keywords = new Set(
  "fn pub let use mut function return def for in as from import async await if else const var export class new match impl type interface SELECT FROM WHERE ORDER LIMIT CREATE INDEX ON AND DESC ASC WITH GROUP JOIN BY EXPLAIN ANALYZE".split(
    " ",
  ),
)

function code(text: string) {
  const parts = text.split(syntax)
  return parts.map((piece, i) => {
    if (i % 2 === 0) return piece
    if (/^["'\x60]/.test(piece)) return <span class="text-[#9adaa8]">{piece}</span>
    if (/^(\/\/|#)/.test(piece)) return <span class="text-muted">{piece}</span>
    if (/^(true|false|null|None|\d+)$/.test(piece)) return <span class="text-[#f2b88b]">{piece}</span>
    if (keywords.has(piece)) return <span class="text-[#c8a2ff]">{piece}</span>
    if (parts[i + 1]?.startsWith("(")) return <span class="text-sky-300">{piece}</span>
    return piece
  })
}

function renderTokens(tokens: Token[], depth = 0): JSX.Element {
  if (depth > 32) return tokens.map((t) => t.raw).join("")
  const nest = (items: Token[]) => renderTokens(items, depth + 1)
  return tokens.map((token): JSX.Element => {
    if (token.type === "formula") return formula(token)
    const t = token as MarkedToken
    switch (t.type) {
      case "space":
      case "def":
        return null
      case "text":
        return t.tokens ? nest(t.tokens) : t.text
      case "escape":
        return t.text
      case "paragraph":
        return <p>{nest(t.tokens)}</p>
      case "strong":
        return <strong>{nest(t.tokens)}</strong>
      case "em":
        return <em>{nest(t.tokens)}</em>
      case "del":
        return <del>{nest(t.tokens)}</del>
      case "br":
        return <br />
      case "hr":
        return <hr />
      case "blockquote":
        return <blockquote>{nest(t.tokens)}</blockquote>
      case "heading":
        return t.depth <= 2 ? <h2>{nest(t.tokens)}</h2> : <h3>{nest(t.tokens)}</h3>
      case "list":
        return t.ordered ? <ol start={t.start || 1}>{nest(t.items)}</ol> : <ul>{nest(t.items)}</ul>
      case "list_item":
        return <li>{nest(t.tokens)}</li>
      case "checkbox":
        return t.checked ? "☑ " : "☐ "
      case "link":
        return /^https?:\/\/[^\s]+$/i.test(t.href) ? (
          <a href={t.href} target="_blank" rel="noreferrer noopener" title={t.href}>
            {nest(t.tokens)}
          </a>
        ) : (
          t.raw
        )
      case "codespan":
        return <code>{t.text}</code>
      case "code":
        return (
          <div class="code-block">
            <div class="flex items-center gap-2">
              <CodeXml size={15} />
              {t.lang?.split(" ")[0] || "text"}
              <div class="ml-auto">
                <CopyButton text={t.text} label="Copy code" />
              </div>
            </div>
            <pre>
              <code>{t.lang ? code(t.text) : t.text}</code>
            </pre>
          </div>
        )
      case "table":
        return (
          <div class="overflow-x-auto">
            <table>
              <thead>
                <tr>
                  {t.header.map((c) => (
                    <th>{nest(c.tokens)}</th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {t.rows.map((row) => (
                  <tr>
                    {row.map((c) => (
                      <td>{nest(c.tokens)}</td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )
      default:
        return token.raw
    }
  })
}
export function Markdown(props: { text: string }) {
  return (
    <div class="prose">
      <ErrorBoundary fallback={() => <p class="whitespace-pre-wrap">{props.text}</p>}>
        {renderTokens(markdown.lexer(props.text))}
      </ErrorBoundary>
    </div>
  )
}
