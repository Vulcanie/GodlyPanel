import { useEffect, useState } from "react";
import { api } from "../api/client";

// What this machine's OS can do, from GET /api/platform. Until it answers, everything is treated as available so the
// Windows layout never flickers; on Linux the Windows-only panels disappear once the answer arrives.
const DEFAULT = { id: "windows", features: { windowControl: true, firewallRules: true, tray: true, selfUpdate: true, systemd: false } };
let cached = null;
let pending = null;

export function usePlatform() {
	const [value, setValue] = useState(cached ?? DEFAULT);
	useEffect(() => {
		if (cached) return;
		pending ??= api.get("/api/platform").then((p) => (cached = p), () => null);
		let live = true;
		pending.then((p) => live && p && setValue(p));
		return () => {
			live = false;
		};
	}, []);
	return value;
}
