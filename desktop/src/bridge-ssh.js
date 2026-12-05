"use strict";

const fs = require("node:fs");
const net = require("node:net");
const os = require("node:os");
const path = require("node:path");

function proxyPort(host, port) {
  if (port !== 443 && (port < 50001 || port > 50010)) return null;
  const home = process.env.XEDOC_HOME || path.join(os.homedir(), ".xedoc");
  let descriptor;
  try {
    descriptor = fs.openSync(path.join(home, "bridge", "connector", "connector.json"),
      fs.constants.O_RDONLY | (fs.constants.O_NOFOLLOW || 0) | (fs.constants.O_NONBLOCK || 0));
    const info = fs.fstatSync(descriptor);
    if (!info.isFile() || info.size > 64 * 1024
        || (process.platform !== "win32" && (info.uid !== process.getuid() || (info.mode & 0o077)))) {
      throw new Error("Bridge connector configuration must be bounded and owner-private.");
    }
    const bytes = Buffer.alloc(64 * 1024 + 1);
    let length = 0;
    while (length < bytes.length) {
      const count = fs.readSync(descriptor, bytes, length, bytes.length - length, null);
      if (!count) break;
      length += count;
    }
    if (length > 64 * 1024) throw new Error("Bridge connector configuration is too large.");
    const config = JSON.parse(bytes.subarray(0, length).toString("utf8"));
    if (config.relay_host?.toLowerCase() !== host || config.ssh == null) return null;
    const proxy = config.ssh.proxy_port;
    if (!Number.isInteger(proxy) || proxy < 1024 || proxy > 65535 || (proxy >= 50001 && proxy <= 50010)) {
      throw new Error("Invalid SSH bridge proxy port.");
    }
    return proxy;
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw error;
  } finally {
    if (descriptor !== undefined) fs.closeSync(descriptor);
  }
}

// Only the explicitly configured relay uses SSH. A failed proxy never retries directly.
async function bridgeSocket(host, port, timeout) {
  const proxy = proxyPort(host, port);
  if (proxy === null) return undefined;
  const hostname = Buffer.from(host, "ascii");
  if (!hostname.length || hostname.length > 253 || !/^[a-z0-9.-]+$/.test(host)) {
    throw new Error("Invalid SSH bridge relay hostname.");
  }
  return new Promise((resolve, reject) => {
    const socket = net.createConnection({ host: "127.0.0.1", port: proxy });
    let bytes = Buffer.alloc(0);
    let greeted = false;
    const timer = setTimeout(() => fail(Object.assign(new Error("SSH bridge proxy timed out."), {
      code: "ETIMEDOUT",
    })), timeout);
    const cleanup = () => {
      clearTimeout(timer);
      socket.off("data", receive).off("error", fail).off("close", closed);
    };
    const fail = (error) => {
      cleanup();
      socket.destroy();
      reject(error);
    };
    const closed = () => fail(new Error("SSH bridge proxy closed during negotiation."));
    const receive = (chunk) => {
      bytes = Buffer.concat([bytes, chunk]);
      if (bytes.length > 512) {
        fail(new Error("Oversized SSH bridge proxy reply."));
        return;
      }
      if (!greeted) {
        if (bytes.length < 2) return;
        if (bytes[0] !== 5 || bytes[1] !== 0) {
          fail(new Error("SSH bridge proxy rejected SOCKS5 authentication."));
          return;
        }
        bytes = bytes.subarray(2);
        greeted = true;
        const request = Buffer.alloc(hostname.length + 7);
        request.set([5, 1, 0, 3, hostname.length]);
        hostname.copy(request, 5);
        request.writeUInt16BE(port, request.length - 2);
        socket.write(request);
      }
      if (bytes.length < 4) return;
      const kind = bytes[3];
      if (bytes[0] !== 5 || bytes[1] !== 0 || bytes[2] !== 0 || ![1, 3, 4].includes(kind)) {
        fail(new Error("SSH bridge proxy rejected the relay connection."));
        return;
      }
      if (kind === 3 && bytes.length < 5) return;
      if (kind === 3 && bytes[4] === 0) {
        fail(new Error("SSH bridge proxy returned an empty hostname."));
        return;
      }
      const length = kind === 1 ? 10 : kind === 4 ? 22 : 7 + bytes[4];
      if (bytes.length < length) return;
      socket.pause();
      cleanup();
      if (bytes.length > length) socket.unshift(bytes.subarray(length));
      resolve(socket);
    };
    socket.once("connect", () => socket.write(Buffer.from([5, 1, 0])));
    socket.on("data", receive).on("error", fail).on("close", closed);
  });
}

module.exports = { bridgeSocket };
