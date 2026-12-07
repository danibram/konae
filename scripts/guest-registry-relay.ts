import { createConnection, type Socket } from "node:net";
import type { NetBackend } from "unkernel/node";

export function registryRelay(path: string): Pick<NetBackend, "connect" | "close"> {
  const sockets = new Set<Socket>();
  return {
    connect(_target, events) {
      const socket = createConnection({ path, allowHalfOpen: true });
      sockets.add(socket);
      let failure: Error | null = null;
      let destroyed = false;
      socket.on("connect", events.onConnect);
      socket.on("data", events.onData);
      socket.on("end", events.onEnd);
      socket.on("drain", events.onDrain);
      socket.on("error", error => { failure = error; });
      socket.on("close", () => {
        sockets.delete(socket);
        if (!destroyed) events.onClose(failure);
      });
      return {
        write(bytes) { socket.write(bytes); },
        end() { socket.end(); },
        destroy() { destroyed = true; socket.destroy(); },
        pause() { socket.pause(); },
        resume() { socket.resume(); },
        get buffered() { return socket.writableLength; },
      };
    },
    close() {
      for (const socket of sockets) socket.destroy();
    },
  };
}
