/**
 * A small TypeScript/Node client for the Typic protocol (version 1).
 *
 * Typic listens on a Unix domain socket. This client has no dependencies beyond Node.
 *
 *   const client = await TypicClient.connect();
 *   const session = await client.createSession({ workspace: process.cwd() });
 *   client.on("event", (frame) => console.log(frame));
 *   await client.subscribe(session.id);
 *   await client.sendMessage(session.id, "hello");
 */
import { createInterface } from "node:readline";
import { connect, type Socket } from "node:net";
import { join } from "node:path";

export interface SessionInfo {
  id: string;
  title?: string;
  provider: string;
  model: string;
  created_ms: number;
  workspace: string;
  context_window?: number;
  input_price?: number;
  output_price?: number;
  cost_usd?: number;
  budget_usd?: number;
  mode: string;
  plan?: { text: string; status: string }[];
  parent_id?: string;
  busy: boolean;
}

export interface EventFrame {
  type: "event";
  session_id: string;
  seq: number;
  event: Record<string, unknown>;
}

type Pending = {
  resolve: (value: any) => void;
  reject: (error: Error) => void;
};

export class TypicError extends Error {
  constructor(public code: string, message: string) {
    super(`${code}: ${message}`);
  }
}

export class TypicClient {
  private nextId = 1;
  private pending = new Map<number, Pending>();
  private backlog: any[] = [];
  private listeners = new Map<string, ((value: any) => void)[]>();

  private constructor(private socket: Socket) {
    const lines = createInterface({ input: socket });
    lines.on("line", (line) => this.onLine(line));
    socket.on("close", () => {
      for (const request of this.pending.values()) {
        request.reject(new TypicError("closed", "the service closed the connection"));
      }
      this.pending.clear();
    });
  }

  static async connect(
    path = process.env.TYPIC_SOCKET ??
      join(process.env.XDG_RUNTIME_DIR ?? `/run/user/${process.getuid?.() ?? 1000}`, "typic", "typic.sock"),
    name = "typic-typescript/0.1",
  ): Promise<TypicClient> {
    const socket = connect(path);
    await new Promise<void>((resolve, reject) => {
      socket.once("connect", resolve);
      socket.once("error", reject);
    });
    const client = new TypicClient(socket);
    await client.handshake(name);
    return client;
  }

  static async connectTcp(
    host: string,
    port: number,
    token: string,
    name = "typic-typescript/0.1",
  ): Promise<TypicClient> {
    const socket = connect({ host, port });
    await new Promise<void>((resolve, reject) => {
      socket.once("connect", resolve);
      socket.once("error", reject);
    });
    socket.write(token + "\n");
    const client = new TypicClient(socket);
    await client.handshake(name);
    return client;
  }

  private async handshake(name: string): Promise<void> {
    const hello = await this.call("hello", { protocol_version: 1, client: name });
    if (hello.protocol_version !== 1) {
      throw new TypicError("version_mismatch", `service speaks ${hello.protocol_version}`);
    }
  }

  close(): void {
    this.socket.end();
  }

  on(event: string, listener: (value: any) => void): void {
    const list = this.listeners.get(event) ?? [];
    list.push(listener);
    this.listeners.set(event, list);
  }

  private emit(event: string, value: any): void {
    for (const listener of this.listeners.get(event) ?? []) listener(value);
  }

  private onLine(line: string): void {
    let frame: any;
    try {
      frame = JSON.parse(line);
    } catch {
      return;
    }
    if (frame.type === "response" && this.pending.has(frame.id)) {
      const request = this.pending.get(frame.id)!;
      this.pending.delete(frame.id);
      if (frame.error) request.reject(new TypicError(frame.error.code, frame.error.message));
      else request.resolve(frame.result ?? {});
      return;
    }
    if (frame.type === "event") {
      this.emit("event", frame);
      this.emit(frame.event?.type ?? "unknown", frame);
      return;
    }
    this.backlog.push(frame);
  }

  call(method: string, params: Record<string, unknown> = {}): Promise<any> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.socket.write(JSON.stringify({ id, method, ...params }) + "\n");
    });
  }

  async createSession(params: Record<string, unknown>): Promise<SessionInfo> {
    return (await this.call("create_session", params)).session;
  }

  async listSessions(): Promise<SessionInfo[]> {
    return (await this.call("list_sessions")).sessions;
  }

  async subscribe(sessionId: string): Promise<SessionInfo> {
    return (await this.call("subscribe", { session_id: sessionId })).session;
  }

  async sendMessage(sessionId: string, text: string, attachments: string[] = []): Promise<void> {
    await this.call("send_message", {
      session_id: sessionId,
      text,
      attachments: attachments.map((path) => ({ path })),
    });
  }

  async cancel(sessionId: string): Promise<boolean> {
    return Boolean((await this.call("cancel", { session_id: sessionId })).cancelled);
  }

  async permissionReply(
    sessionId: string,
    requestId: number,
    allow: boolean,
    remember = false,
  ): Promise<void> {
    await this.call("permission_reply", {
      session_id: sessionId,
      request_id: requestId,
      allow,
      remember,
    });
  }
}

export default TypicClient;
