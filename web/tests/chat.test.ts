import { test } from "node:test"
import assert from "node:assert/strict"
import {
  splitAnswer,
  append,
  attach,
  bytes,
  canSeeImages,
  prompt,
  routeFor,
  stripPng,
  titleOf,
  updateView,
  type Discovery,
  type Line,
  type Model,
  type Session,
  type Worker,
} from "../src/model.ts"
import { query, wire } from "../src/gateway.ts"

const model: Model = {
  selector: "gpu/vision",
  model: "test",
  provider: "gpu",
  origin: "offline",
  destination: "local",
  features: ["images"],
  context_tokens: 8192,
  billing_owner: "lab",
  outbound: "workspace",
}
const worker: Worker = { worker: "alpha", online: true, models: [model], image: true, sections: [], tools: [] }
const data: Discovery = {
  agent_host: { id: "host", origin: "test" },
  workers: [worker],
  providers: [{ provider: "gpu", choices: { "gpu/vision": "pinned" } }],
}

test("a new session requires an online authorized pair and an exact gateway choice", () => {
  const route = routeFor(data, worker, model)!
  assert.deepEqual(route, { worker: "alpha", agent: "host", profile: "gpu/vision", choice: "pinned" })
  assert.equal(new URLSearchParams(query(route)).get("profile"), model.selector)
  assert.equal(routeFor(data, { ...worker, online: false }, model), undefined)
  assert.equal(routeFor(data, { ...worker, models: [] }, model), undefined)
  assert.equal(routeFor({ ...data, providers: [] }, worker, model), undefined)
  assert.equal(
    wire({ op: "open", session: "new", after: 0 }),
    '{"version":1,"body":{"op":"open","session":"new","after":0}}\n',
  )
})

test("images require a remote model, workspace disclosure and an image grant", async () => {
  assert.ok(canSeeImages(worker, model))
  assert.ok(!canSeeImages({ ...worker, image: false }, model))
  assert.ok(!canSeeImages(worker, { ...model, selector: "direct" }))
  assert.ok(!canSeeImages(worker, { ...model, outbound: "prompt_only" }))
  assert.ok(!canSeeImages(worker, { ...model, features: [] }))
  await assert.rejects(attach(new File(["data"], "a.png", { type: "image/png" }), false), /image access/)
})

test("strip ancillary PNG chunks and reject an incomplete chunk", async () => {
  const source = new Uint8Array([
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 0, 116, 69, 88, 116, 0, 0, 0, 0, 0, 0, 0, 0, 73, 69, 78, 68, 0, 0,
    0, 0,
  ])
  const actual = new Uint8Array(await stripPng(source.buffer).arrayBuffer())
  assert.deepEqual(actual, new Uint8Array([...source.slice(0, 8), ...source.slice(20)]))
  assert.throws(() => stripPng(source.slice(0, -1).buffer))
})

test("UTF-8 prompt accounting includes file labels, excludes image bytes, rejects binary", async () => {
  const part = await attach(new File(["ℵ"], "a\n.txt"), false)
  const text = prompt(" read ", [part, { name: "photo", image: new Blob(["abc"]) }])
  assert.equal(text, 'read\n\nAttached file "a.txt"\nℵ')
  assert.equal(bytes(text), text.length + 2)
  await assert.rejects(attach(new File(["a".repeat(4097)], "big.txt"), false))
  await assert.rejects(attach(new File(["a\0b"], "bin"), false))
  await assert.rejects(attach(new File([new Uint8Array([255])], "bin"), false))
})

test("view edits do not send target or permission changes", () => {
  const s: Session = {
    session: "id",
    worker: "alpha",
    profile: "gpu/vision",
    writable: true,
    active: false,
    manage: false,
    preview: "First\u202e line",
    workspace: "1",
  }
  assert.equal(titleOf(s), "First line")
  assert.deepEqual(updateView(s, { pinned: true, title: "Mine" }), {
    op: "edit",
    session: "id",
    title: "Mine",
    workspace: "1",
    pinned: true,
    archived: false,
  })
})

test("coalesce only adjacent assistant deltas and bound retained activity", () => {
  const line: Line = { label: "Assistant", sequence: 1, text: "abc" }
  let lines = append([line], { ...line, text: "def", sequence: 2 })
  assert.equal(lines[0].text, "abcdef")
  for (let i = 3; i < 300; i++) lines = append(lines, { label: "Notice", text: "next", sequence: i })
  assert.equal(lines.length, 200)
  assert.equal(lines[0].sequence, 100)
})

test("only a leading public thinking block is separated from streamed text", () => {
  assert.deepEqual(splitAnswer("<think>progress"), { note: "progress", answer: "" })
  assert.deepEqual(splitAnswer("<think>progress</think> answer"), { note: "progress", answer: "answer" })
  assert.deepEqual(splitAnswer("quote <think>"), { answer: "quote <think>" })
})
