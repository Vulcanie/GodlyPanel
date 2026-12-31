const none = () => {
	throw new Error("Modpacks are not available in the interface tests.");
};
export const getUploadManifest = none;
export const resolveAndDownloadMods = none;
export const installOverrides = none;
export const cleanupUpload = none;
