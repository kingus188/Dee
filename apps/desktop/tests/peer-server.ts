import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { randomBytes } from "node:crypto";
import { join } from "node:path";
import type { PeerJob } from "@assistant/runtime";
import { launch, post, readView, responseEvents } from "../../../tests/dist/helpers.js";

// Only the model endpoint is simulated. Both desktop transports connect to dee-server.
export async function peerServer(directory: string) {
  const token = randomBytes(32).toString("base64url");
  const calls: string[] = [];
  let delegation: { target: string; task: string } | undefined;
  const provider = createServer(async (req, res) => {
    try {
      let raw = "";
      for await (const chunk of req) raw += chunk;
      const body = JSON.parse(raw);
      const transcript: string = body.input.at(-1).content[0].text;
      calls.push(transcript);
      const answer = { text: "source acknowledged", tool: "", arguments: "" };
      if (delegation && body.text?.format?.schema) {
        answer.tool = "delegate_to_peer";
        answer.arguments = JSON.stringify(delegation);
        answer.text = "";
        delegation = undefined;
      }
      res.writeHead(200, { "content-type": "text/event-stream" });
      res.end(responseEvents(body.text?.format?.schema ? answer : "server relay result"));
    } catch {
      res.writeHead(400).end("Invalid local test request");
    }
  });
  provider.listen(0, "127.0.0.1");
  await once(provider, "listening");
  const address = provider.address();
  assert.ok(address && typeof address === "object");
  const dir = join(directory, "server");
  try {
    const service = await launch(dir, {
      PEER_TOKEN: token, LLM_BASE_URL: "http://127.0.0.1:" + address.port + "/v1",
    });
    service.child.once("exit", () => provider.close());
    const { origin } = service;
    async function request<T>(path: string, body?: object) {
      const response = await fetch(origin + "/api/peers/tasks" + path, {
        method: body ? "POST" : "GET", headers: { authorization: "Bearer " + token, "content-type": "application/json" },
        body: JSON.stringify(body),
      });
      assert.ok(response.ok, path + " returned " + response.status);
      return await response.json() as T;
    }
    async function list(device: string): Promise<PeerJob[]> {
      return (await request<{ items: PeerJob[] }>("?deviceId=" + device)).items;
    }
    async function submit(text: string) {
      const { id } = await post(origin, "/api/conversations");
      await post(origin, "/api/conversations/" + id + "/messages", { text });
      await readView(origin, id, view => !view.busy && view.entries.some(e => e.text === "source acknowledged"));
      return id as number;
    }
    return {
      origin, token, calls, dir, submit, list, close: service.close,
      async issue(device: string, task: string) {
        await list(device);
        delegation = { target: device, task };
        await submit(task);
        const job = (await list(device)).find(item => item.task === task);
        assert.ok(job, "expected a delegated job from the server conversation");
        return job;
      },
      async get(device: string, id: string): Promise<PeerJob> {
        return (await request<{ item: PeerJob }>("/" + id + "?deviceId=" + device)).item;
      },
      async cancel(device: string, id: string): Promise<PeerJob> {
        return (await request<{ item: PeerJob }>("/" + id + "/cancel", { deviceId: device })).item;
      },
    };
  } catch (error) {
    provider.close();
    throw error;
  }
}
