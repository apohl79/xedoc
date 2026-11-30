"use strict";

const { EventEmitter } = require("node:events");
const pairing = require("./pairing");

const FRESHNESS_GRACE = 90_000;

class HostDiscovery extends EventEmitter {
  constructor() {
    super();
    this.hosts = [];
    this.scanning = false;
    this.status = "Checking paired hosts…";
    this.generation = 0;
    this.routes = new Map();
    this.timer = null;
    this.freshnessTimer = null;
  }

  snapshot() {
    return { hosts: this.hosts, scanning: this.scanning, status: this.status };
  }

  publish() {
    this.emit("change", this.snapshot());
  }

  stop() {
    this.generation += 1;
    clearTimeout(this.timer);
    clearInterval(this.freshnessTimer);
    this.scanning = false;
  }

  scan() {
    this.stop();
    this.scanning = true;
    this.updateHosts();
    const current = this.generation;
    this.freshnessTimer = setInterval(() => this.updateHosts(), 15_000);
    this.probePaired(current);
  }

  async probePaired(current) {
    const pending = pairing.pairedHosts();
    const worker = async () => {
      for (let host = pending.shift(); host; host = pending.shift()) {
        let available = null;
        let rejected = false;
        try {
          available = await pairing.availableHost(host);
        } catch {
          rejected = true;
        }
        if (this.generation !== current) return;
        if (available) {
          this.routes.set(host.url, { host: available, lastSuccess: Date.now(), available: true });
        } else if (rejected) {
          this.routes.delete(host.url);
        } else {
          const previous = this.routes.get(host.url);
          if (previous) previous.available = false;
        }
      }
    };
    await Promise.all(Array.from({ length: 4 }, worker));
    if (this.generation !== current) return;
    this.scanning = false;
    this.updateHosts();
    this.timer = setTimeout(() => this.probePaired(current), 15_000);
  }

  updateHosts() {
    const paired = new Set(pairing.pairedHosts().map((host) => host.url));
    const now = Date.now();
    const selected = new Map();
    for (const [url, entry] of this.routes) {
      if (!paired.has(url) || now - entry.lastSuccess >= FRESHNESS_GRACE) {
        this.routes.delete(url);
        continue;
      }
      const key = entry.host.pairingId ?? url;
      const rank = (entry.available ? 2 : 0) + (entry.host.route === "direct" ? 1 : 0);
      if (!selected.has(key) || rank > selected.get(key).rank) selected.set(key, { ...entry, rank });
    }
    this.hosts = [...selected.values()].map((entry) => entry.host)
      .sort((left, right) => left.hostname.localeCompare(right.hostname, undefined, { numeric: true }));
    this.status = this.scanning ? "Checking paired hosts…"
      : this.hosts.length ? "Paired hosts available" : "No paired hosts available. Pair a host to connect.";
    this.publish();
  }
}

module.exports = { HostDiscovery };
