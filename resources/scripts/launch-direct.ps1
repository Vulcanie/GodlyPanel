# Starts a game program directly (no .bat, no cmd) as an independent process with the given window style.
# Used by services/directLaunch.js for games that have a pack. Values arrive as separate parameters, so nothing
# is built into one quoted command string. The environment is inherited from the calling process.
param(
	[Parameter(Mandatory = $true)]
	[string]$FilePath,

	[Parameter(Mandatory = $false)]
	[string]$WorkingDir,

	[Parameter(Mandatory = $false)]
	[string]$ArgLine,

	[Parameter(Mandatory = $false)]
	[ValidateSet("Hidden", "Minimized")]
	[string]$WindowStyle = "Hidden"
)

$startArgs = @{
	FilePath    = $FilePath
	WindowStyle = $WindowStyle
}
if ($WorkingDir) { $startArgs["WorkingDirectory"] = $WorkingDir }
if ($ArgLine) { $startArgs["ArgumentList"] = $ArgLine }

Start-Process @startArgs
