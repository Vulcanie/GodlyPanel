import { broadcastSseEvent, clientCount } from "./services/sseHub.js";
import { shell } from "./services/shellChannel.js";
import { localAddresses } from "./middleware/lanOnly.js";
import { lockDownDataDir } from "./util/lockDownDataDir.js";
import { pollServers } from "./services/pollingService.js";
import { rustOwned, pumpFeed } from "./services/processClient.js";
import { ingestActivity } from "./services/activityLog.js";
import { relayBackupProgress } from "./services/backupService.js";
import { checkAndHandleUpdates } from "./services/autoUpdateService.js";
import { getSystemStats } from "./services/systemStats.js";
import { getServerResourceStats } from "./services/serverResourceStats.js";
import { discordEnabled } from "./services/discordService.js";
import { sweepWindowsOnBoot } from "./services/serverWindows.js";
import { cleanupStaleUploads } from "./services/modpackService.js";
import { killTrackedSteamCmd, hasActiveJobs } from "./services/processRegistry.js";
import { checkForPanelUpdate } from "./services/panelUpdate.js";
import { markHealthy } from "./services/selfUpdate.js";
import { ensureDataDirs, paths } from "./paths.js";
import { getConfig, onConfigChange } from "./config/configStore.js";
import { createApp } from "./app.js";
import { resumeCommunityView, stopCommunityView } from "./services/communityView.js";
import { tailscaleStatus } from "./services/tailscale.js";
import { tickScheduler } from "./services/scheduler.js";
import { checkServersOnce, startAutoStartServers } from "./services/crashWatcher.js";
import { sweepPartialBackups, onBackupFinished } from "./services/backupService.js";
import { applyBotSettings, stopBot } from "./services/discordBot.js";
import { replicateBackup, retryReplication, checkDestinations } from "./services/backupDestinations.js";
import { startNotifier, checkDisks } from "./services/notifier.js";
import { startAuditFeed } from "./services/auditFeed.js";
import { tidyStoredAddresses } from "./services/serverAddresses.js";
import { sampleOnce } from "./services/metricsSampler.js";
import { rescan } from "./services/storageService.js";
import { opsRustOwned } from "./services/opsClient.js";
import { registerTimer, scheduleAll, rescheduleAll, stopAll } from "./timerManager.js";

// Exit code the supervisor reads as "died on purpose, restart me" so it can
// tell a deliberate bail-out from a genuine crash (segfault, OOM).
const FATAL_EXIT_CODE = 17;

// An uncaught exception leaves us in an unknown state, so bail and let the
// supervisor restart cleanly rather than limping on. An unhandled REJECTION is
// different: under the old PM2 setup a flaky gamedig socket self-healed
// invisibly on the next poll, and killing the process for one of those would
// turn a transient network blip into a visibly crashed panel for any user who
// happens to have one odd server. Log it and keep running.
process.on("uncaughtException", (err) => {
	console.error("[FATAL] Uncaught exception:", err);
	process.exit(FATAL_EXIT_CODE);
});

process.on("unhandledRejection", (reason) => {
	console.error("[WARN] Unhandled promise rejection:", reason);
});

ensureDataDirs();

// The data folder holds every secret the panel keeps. Limit it to the account running the panel (and SYSTEM
// and Administrators) rather than leaving it open to every account on the PC. In the background, and a failure
// only means the permissions stay as they were.
lockDownDataDir(paths.dataDir).then((result) => {
	if (result.error) console.warn(`[security] Couldn't restrict the data folder's permissions: ${result.error}`);
	else if (!result.skipped) console.log("[security] The data folder is now limited to this Windows account, SYSTEM and Administrators.");
});

// Load the data folder and build the HTTP application (app.js). Everything below is what turns it into a running service:
// the port, the recurring jobs, and shutdown.
const app = await createApp();
const config = getConfig();

const PORT = Number(process.env.GHP_PORT) || config.http.port;
const HOST = config.http.bindAll ? "0.0.0.0" : "127.0.0.1";

// Every recurring job goes through the timer manager so intervals can be
// changed from settings without a restart.
// With the daemon owning the process engine (GP_PROCESS_OWNER=rust) it does the polling; this process only takes its answers,
// often enough that the dashboard stays as live as before, and hands on the activity it writes.
registerTimer(
	"servers",
	() => pollServers(),
	(c) => c.polling.serversMs,
	() => !rustOwned(),
);
registerTimer("engine-mirror", () => pollServers(), () => 2_000, () => rustOwned());
registerTimer("engine-feed", () => pumpFeed((event) => (event?.type === "backup_progress" ? relayBackupProgress(event) : ingestActivity(event))), () => 2_000, () => rustOwned());
// Run a reader and push its result to every connected dashboard.
const publish = (label, read, type, key) => () =>
	read()
		.then((value) => broadcastSseEvent({ type, [key]: value }))
		.catch((err) => console.error(`[${label}] Failed to read: ${err.message}`));

registerTimer(
	"system-stats",
	publish("system-stats", getSystemStats, "system_stats", "stats"),
	(c) => c.polling.systemStatsMs,
);
registerTimer(
	"server-stats",
	// Skipped while nobody is watching and Discord isn't showing it: this is a
	// PowerShell round trip of a second or more, for a number no one would see.
	// A viewer who arrives later gets a fresh reading on demand.
	() => {
		if (clientCount() > 0 || discordEnabled()) {
			publish("server-stats", getServerResourceStats, "server_stats", "stats")();
		}
	},
	(c) => c.polling.serverStatsMs,
	(c) => c.polling.enableServerStats,
);
registerTimer(
	"build-check",
	() => {
		checkAndHandleUpdates().catch((err) =>
			console.error("[auto-update] Unexpected error in update check:", err),
		);
	},
	(c) => c.polling.buildCheckMs,
	// Off by default: this can escalate to updating and restarting real
	// servers, which is not something a panel should do until asked.
	(c) => c.polling.enableBuildCheck,
);
registerTimer(
	"upload-sweep",
	() => cleanupStaleUploads(),
	(c) => c.polling.uploadSweepMs,
);
// Schedules and crash recovery run on their own short, fixed beats: they're about
// reacting promptly, not about how often to poll, so they aren't settings.
// With the daemon owning ops (GP_OPS_OWNER=rust, ADR-014) it runs the scheduler, sampler, offsite copies, storage scans and disk watch.
registerTimer("scheduler", () => tickScheduler().catch((err) => console.error("[schedule]", err)), () => 15_000, () => !opsRustOwned());
registerTimer("crash-watch", () => checkServersOnce().catch((err) => console.error("[recovery]", err)), () => 5_000);
registerTimer(
	"panel-update-check",
	() => checkForPanelUpdate().catch(() => {}),
	() => 6 * 3600_000,
	(c) => c.updates.check,
);
registerTimer("metrics", () => sampleOnce().catch((err) => console.error("[metrics]", err)), (c) => c.metrics.sampleSec * 1000, (c) => c.metrics.enabled && !opsRustOwned());
onBackupFinished((server, id) => (opsRustOwned() ? undefined : replicateBackup(server, id)));
registerTimer("offsite-retry", () => retryReplication().catch((err) => console.error("[offsite]", err)), () => 10 * 60_000, () => !opsRustOwned());
registerTimer("offsite-watch", () => checkDestinations(), () => 30 * 60_000, () => !opsRustOwned());
// Keeps this PC's Tailscale name current, so the panel opens by that name as well as by address.
tailscaleStatus().catch(() => {});
registerTimer("tailscale-names", () => tailscaleStatus({ force: true }).catch(() => {}), () => 5 * 60_000);
registerTimer("disk-watch", () => checkDisks().catch((err) => console.error("[disk]", err)), () => 10 * 60_000, () => !opsRustOwned());
registerTimer(
	"storage-scan",
	() => {
		rescan().catch((err) => console.error("[storage] Scan failed:", err.message));
	},
	(c) => c.storage.scanIntervalMs,
	() => !opsRustOwned(),
);

const server = app.listen(PORT, HOST, () => {
	console.log(`API listening on http://${HOST}:${PORT} (data: ${paths.dataDir})`);

	const shareUrls = config.http.bindAll ? localAddresses(PORT) : [];
	if (shareUrls.length > 0) {
		console.log(`[network] Others on your network can use: ${shareUrls.join(", ")}`);
	}
	shell.send({ type: "ready", port: PORT, host: HOST, shareUrls });
	sendStartupSettings(getConfig());

	pollServers();
	if (getConfig().polling.enableServerStats) getServerResourceStats().catch(() => {});
	getSystemStats()
		.then((stats) => broadcastSseEvent({ type: "system_stats", stats }))
		.catch(() => {});
	cleanupStaleUploads();
	// An update that is waiting to hear this version is up (see selfUpdate.js) can stop waiting.
	markHealthy().catch((err) => console.warn("[update] Couldn't write the health marker:", err.message));
	// If the community view was on when the panel last stopped, bring it back.
	resumeCommunityView().catch(() => {});

	// Servers already running when the panel starts still have their windows.
	setTimeout(() => sweepWindowsOnBoot(), 15_000);

	// After the first poll has said who is already running, start the servers set
	// to start with the panel.
	setTimeout(() => startAutoStartServers().catch((err) => console.error("[autostart]", err)), 12_000);
	if (!opsRustOwned()) sweepPartialBackups().catch(() => {});
	applyBotSettings();
	startNotifier();
	startAuditFeed();
	tidyStoredAddresses().catch((err) => console.error("[addresses]", err));
	if (getConfig().updates.check) setTimeout(() => checkForPanelUpdate().catch(() => {}), 60_000);
	if (!opsRustOwned()) setTimeout(() => checkDisks().catch(() => {}), 30_000);
	setTimeout(() => checkDestinations(), 90_000);

	// Deferred: the first poll matters more than the disk figure, and a walk
	// of every game install is heavy enough not to want it competing.
	setTimeout(() => {
		rescan().catch((err) => console.error("[storage] Initial scan failed:", err.message));
	}, 60_000);

	scheduleAll(getConfig());
});

// The desktop shell owns the Windows login entry; tell it what the settings say.
function sendStartupSettings(config) {
	shell.send({ type: "startup-settings", openAtLogin: config.startup.openAtLogin, startHidden: config.startup.startHidden });
}

onConfigChange((next, changed) => {
	if (changed.includes("network.publicAddress")) tidyStoredAddresses().then(() => pollServers()).catch((err) => console.error("[addresses]", err));
	if (changed.some((p) => p.startsWith("polling."))) rescheduleAll(next);
	if (changed.some((p) => p.startsWith("startup."))) sendStartupSettings(next);
});

server.on("error", (err) => {
	console.error("[FATAL] Could not bind HTTP server:", err.message);
	shell.send({ type: "bind-error", code: err.code, port: PORT });
	process.exit(FATAL_EXIT_CODE);
});

let shuttingDown = false;

function shutdown(reason) {
	if (shuttingDown) return;
	shuttingDown = true;
	console.log(`[shutdown] ${reason}`);

	stopAll();
	stopBot();
	stopCommunityView().catch(() => {});

	// Game servers are launched as genuinely independent processes and are
	// meant to outlive us. In-flight SteamCMD installs are not — they're
	// grandchildren of this process that Windows won't clean up on its own, so
	// they'd keep writing into a half-installed folder after we exit.
	killTrackedSteamCmd();

	server.close(() => {
		console.log("[shutdown] HTTP server closed.");
		process.exit(0);
	});
	setTimeout(() => process.exit(0), 5000).unref();
}

// Windows has no meaningful SIGTERM for a child, so the supervisor asks over the shell channel (IPC or stdin) instead. Signals are still handled for a plain `node` run.
shell.on((msg) => {
	if (msg?.type === "shutdown") shutdown("requested by supervisor");
	if (msg?.type === "query-active-jobs") {
		shell.send({ type: "active-jobs", jobs: hasActiveJobs() });
	}
});

process.on("SIGTERM", () => shutdown("SIGTERM"));
process.on("SIGINT", () => shutdown("SIGINT"));

export default app;
