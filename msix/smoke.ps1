[CmdletBinding()]
param(
    [ValidateSet('x64')]
    [string]$Architecture,
    [string]$ExecutablePath,
    [string]$ApplicationUserModelId,
    [ValidatePattern('\A[0-9]+\.[0-9]+\.[0-9]+\.0\z')][string]$ExpectedReleaseVersion,
    [ValidateRange(0, 120)][int]$ObserveSeconds = 0,
    [ValidateRange(640, 3840)][int]$WindowWidth = 640,
    [ValidateRange(480, 2160)][int]$WindowHeight = 480,
    # Also hides the window in the notification area and brings it back with a click
    # on its icon. Like any click on the icon this brings the window to the front and
    # takes the keyboard from whoever is using the machine, so it has to be asked for.
    [switch]$TrayRestore,
    # Runs the app on a desktop of its own that is never shown, where nothing it does
    # can be seen or take the keyboard, so the tray check is included. Needs a directly
    # started executable and a multithreaded host: "powershell -MTA -File ...".
    [switch]$HiddenDesktop
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $Architecture) { throw 'Missing Architecture. Specify x64; no confirmation is requested.' }
$repoRoot = Split-Path -Parent $PSScriptRoot
$target = @{ x64 = 'x86_64-pc-windows-msvc' }[$Architecture]
$executable = if ($ExecutablePath) { (Resolve-Path -LiteralPath $ExecutablePath).Path } else {
    Join-Path $repoRoot "target/$target/release/contrac.exe"
}
if (-not (Test-Path -LiteralPath $executable)) { throw "Missing release executable: $executable" }
if (-not [Environment]::UserInteractive) { throw 'Run this check in an interactive Windows desktop session.' }
if ($PSBoundParameters.ContainsKey('WindowWidth') -ne $PSBoundParameters.ContainsKey('WindowHeight')) {
    throw 'Specify both WindowWidth and WindowHeight, or neither.'
}
if ($HiddenDesktop) {
    if ($ApplicationUserModelId) { throw 'HiddenDesktop needs a directly started executable.' }
    # A single-threaded apartment gives the thread a hidden window, and a thread that
    # owns a window cannot move to another desktop.
    if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne 'MTA') {
        throw 'HiddenDesktop needs a multithreaded host: start this script with "powershell -MTA -File ...".'
    }
    $TrayRestore = $true
}
$outputDirectory = Join-Path $repoRoot "target/smoke/$Architecture/$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null

Add-Type -AssemblyName System.Drawing
if (-not ('ContracSmoke.Native' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
namespace ContracSmoke {
    [ComImport, Guid("2e941141-7f97-4756-ba1d-9decde894a3d"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    interface IApplicationActivationManager {
        [PreserveSig] int ActivateApplication([MarshalAs(UnmanagedType.LPWStr)] string applicationUserModelId,
            [MarshalAs(UnmanagedType.LPWStr)] string arguments, uint options, out uint processId);
    }
    public static class Native {
        public static int Activate(string applicationUserModelId) {
            var manager = (IApplicationActivationManager)Activator.CreateInstance(
                Type.GetTypeFromCLSID(new Guid("45ba127d-10a8-46ea-8ab7-56ea9078943c")));
            try {
                uint processId;
                Marshal.ThrowExceptionForHR(manager.ActivateApplication(applicationUserModelId, null, 2, out processId));
                return checked((int)processId);
            } finally { Marshal.FinalReleaseComObject(manager); }
        }
        public delegate bool Enumerate(IntPtr handle, IntPtr parameter);
        [StructLayout(LayoutKind.Sequential)]
        public struct Rectangle { public int Left, Top, Right, Bottom; }
        [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr parent, Enumerate callback, IntPtr parameter);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr handle, StringBuilder value, int size);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageTimeout(IntPtr handle, uint message, UIntPtr parameter, StringBuilder value, uint flags, uint timeout, out UIntPtr result);
        [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr handle, uint message, IntPtr parameter, IntPtr value);
        [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr handle, out Rectangle rectangle);
        [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr handle, int left, int top, int width, int height, bool repaint);
        [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr handle, IntPtr context, uint flags);
        [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
        [DllImport("user32.dll")] public static extern IntPtr GetWindowDpiAwarenessContext(IntPtr handle);
        [DllImport("user32.dll")] public static extern int GetAwarenessFromDpiAwarenessContext(IntPtr context);
        [DllImport("kernel32.dll", SetLastError = true)] public static extern bool GetExitCodeProcess(IntPtr process, out uint exitCode);
        [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr handle);
        [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr handle);
        [DllImport("user32.dll")] public static extern int GetWindowLongW(IntPtr handle, int index);
        [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr handle);
        [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        struct StartupInfo {
            public int Size; public string Reserved, Desktop, Title;
            public int X, Y, XSize, YSize, XCountChars, YCountChars, FillAttribute, Flags;
            public short ShowWindow, Reserved2Size; public IntPtr Reserved2, StdInput, StdOutput, StdError;
        }
        [StructLayout(LayoutKind.Sequential)]
        struct ProcessInformation { public IntPtr Process, Thread; public int ProcessId, ThreadId; }
        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        static extern bool CreateProcessW(string application, StringBuilder commandLine, IntPtr processAttributes,
            IntPtr threadAttributes, bool inheritHandles, uint flags, IntPtr environment, string directory,
            ref StartupInfo startupInfo, out ProcessInformation information);
        [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
        // Starts the program asking for its window to be shown without being activated
        // (STARTF_USESHOWWINDOW with SW_SHOWNOACTIVATE), so that a test run never takes
        // the keyboard from whoever is using the machine.
        // On `desktop` (as "WinSta0\name") when one is given, otherwise where the caller is.
        public static System.Diagnostics.Process StartWithoutActivating(string executable, string directory, string desktop) {
            var startup = new StartupInfo();
            startup.Size = Marshal.SizeOf(typeof(StartupInfo));
            startup.Desktop = desktop;
            startup.Flags = 1;
            startup.ShowWindow = 4;
            ProcessInformation information;
            if (!CreateProcessW(executable, new StringBuilder("\"" + executable + "\""), IntPtr.Zero, IntPtr.Zero,
                    false, 0, IntPtr.Zero, directory, ref startup, out information))
                throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            try { return System.Diagnostics.Process.GetProcessById(information.ProcessId); }
            finally { CloseHandle(information.Thread); CloseHandle(information.Process); }
        }
        [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        static extern IntPtr CreateDesktopW(string name, IntPtr device, IntPtr mode, int flags, uint access, IntPtr security);
        [DllImport("user32.dll", SetLastError = true)] static extern bool SetThreadDesktop(IntPtr desktop);
        [DllImport("user32.dll")] static extern IntPtr GetThreadDesktop(uint thread);
        [DllImport("user32.dll")] static extern bool CloseDesktop(IntPtr desktop);
        [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
        // Makes a desktop that is never switched to and moves the calling thread onto
        // it: windows can only be found, sent messages and captured from their own
        // desktop. Returns the desktop the thread was on, for LeaveDesktop.
        public static IntPtr EnterNewDesktop(string name, out IntPtr created) {
            IntPtr previous = GetThreadDesktop(GetCurrentThreadId());
            created = CreateDesktopW(name, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
            if (created == IntPtr.Zero) throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
            if (!SetThreadDesktop(created)) {
                int error = Marshal.GetLastWin32Error();
                CloseDesktop(created);
                throw new System.ComponentModel.Win32Exception(error);
            }
            return previous;
        }
        public static void LeaveDesktop(IntPtr previous, IntPtr created) {
            SetThreadDesktop(previous);
            CloseDesktop(created);
        }
        public static IntPtr[] Children(IntPtr parent) {
            var handles = new List<IntPtr>();
            EnumChildWindows(parent, (handle, parameter) => { handles.Add(handle); return true; }, IntPtr.Zero);
            return handles.ToArray();
        }
        public static string Text(IntPtr handle) {
            var text = new StringBuilder(8192);
            UIntPtr result;
            if (SendMessageTimeout(handle, 13, (UIntPtr)text.Capacity, text, 2, 2000, out result) == IntPtr.Zero)
                throw new InvalidOperationException("Control did not respond to WM_GETTEXT");
            return text.ToString();
        }
        public static string Class(IntPtr handle) {
            var text = new StringBuilder(256);
            GetClassName(handle, text, text.Capacity);
            return text.ToString();
        }
    }
}
'@
}

$previousDesktop = [IntPtr]::Zero
$ownDesktop = [IntPtr]::Zero
$desktopName = $null
if ($HiddenDesktop) {
    $desktopName = "contrac-smoke-$PID"
    $previousDesktop = [ContracSmoke.Native]::EnterNewDesktop($desktopName, [ref]$ownDesktop)
    $desktopName = "WinSta0\$desktopName"
}
$process = $null
$previousDpiContext = [IntPtr]::Zero
$settingsKey = 'SOFTWARE\Vivitap\Contrac'
# Show messages is exercised below; preserve its original type, data or absence.
$readSaved = {
    $saved = [pscustomobject]@{ Providers = $null; LogFolder = $null; ShowMessages = $null; ShowMessagesKind = $null }
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($settingsKey)
    if ($key) {
        try {
            $saved.Providers = $key.GetValue('Providers')
            $saved.LogFolder = $key.GetValue('LogFolder')
            if ($key.GetValueNames() -contains 'ShowMessages') {
                $saved.ShowMessages = $key.GetValue('ShowMessages', $null, 'DoNotExpandEnvironmentNames')
                $saved.ShowMessagesKind = $key.GetValueKind('ShowMessages')
            }
        } finally { $key.Dispose() }
    }
    $saved
}
$restoreIncidentSetting = { param($saved)
    if ($null -eq $saved.ShowMessagesKind) {
        $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($settingsKey, $true)
        if ($key) {
            try { $key.DeleteValue('ShowMessages', $false) } finally { $key.Dispose() }
        }
    } else {
        $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($settingsKey)
        try {
            $key.SetValue('ShowMessages', $saved.ShowMessages, $saved.ShowMessagesKind)
        } finally { $key.Dispose() }
    }
}
$describeSaved = { param($saved)
    $providers = if ($null -eq $saved.Providers) { '(none)' } else { $saved.Providers -join ',' }
    "$providers|$($saved.LogFolder)"
}
$savedBefore = $null
$toggledIncidentLog = $false
$previousShowWindow = $env:CONTRAC_SHOW_WINDOW
$env:CONTRAC_SHOW_WINDOW = '1'
try {
    $savedBefore = & $readSaved
    $process = if ($ApplicationUserModelId) {
        Get-Process -Id ([ContracSmoke.Native]::Activate($ApplicationUserModelId))
    } else {
        [ContracSmoke.Native]::StartWithoutActivating($executable, $outputDirectory, $desktopName)
    }
    $processHandle = $process.Handle
    $startupTimer = [Diagnostics.Stopwatch]::StartNew()
    $window = [IntPtr]::Zero
    while ($startupTimer.ElapsedMilliseconds -lt 15000) {
        $process.Refresh()
        if ($process.HasExited) {
            [uint32]$startupExitCode = 0
            if (-not [ContracSmoke.Native]::GetExitCodeProcess($processHandle, [ref]$startupExitCode)) { throw 'Cannot read startup exit code.' }
            throw "App exited before opening a window, code $startupExitCode."
        }
        $window = $process.MainWindowHandle
        if ($window -ne [IntPtr]::Zero) { break }
        $null = $process.WaitForExit(50)
    }
    if ($window -eq [IntPtr]::Zero) { throw 'App has no visible main window.' }
    if (-not $process.WaitForInputIdle(15000)) { throw 'App did not become responsive.' }
    # Launched directly, the app was asked not to activate its window. Whatever else the
    # user brings to the front meanwhile is their business: only the app's own window
    # being in front is a failure. Activation through the shell (a packaged app) always
    # brings the window forward, so there is nothing to check there; nor is there on a
    # desktop nobody is using.
    $checkFocus = -not $ApplicationUserModelId -and -not $HiddenDesktop
    if ($checkFocus -and [ContracSmoke.Native]::GetForegroundWindow() -eq $window) {
        throw 'Launch took the keyboard focus.'
    }
    $windowDpiContext = [ContracSmoke.Native]::GetWindowDpiAwarenessContext($window)
    $dpiAwareness = [ContracSmoke.Native]::GetAwarenessFromDpiAwarenessContext($windowDpiContext)
    if ($dpiAwareness -lt 0 -or $dpiAwareness -gt 2) { throw 'Cannot determine the app DPI awareness.' }
    $previousDpiContext = [ContracSmoke.Native]::SetThreadDpiAwarenessContext($windowDpiContext)
    if ($previousDpiContext -eq [IntPtr]::Zero) { throw 'Cannot match the app DPI context for window capture.' }
    if ([ContracSmoke.Native]::Text($window) -ne 'Connection Tracker') { throw 'Unexpected window title.' }
    $controls = @([ContracSmoke.Native]::Children($window) | ForEach-Object {
        [pscustomobject]@{ Handle = $_; Class = [ContracSmoke.Native]::Class($_); Text = [ContracSmoke.Native]::Text($_) }
    })
    if (@($controls | Where-Object { $_.Class -eq 'Edit' }).Count -ne 1) {
        throw 'Expected only the Settings address EDIT control, with no alternate log.'
    }
    $visible = { param($control) [ContracSmoke.Native]::IsWindowVisible($control.Handle) }
    $incidentPane = @($controls | Where-Object { $_.Class -eq 'Static' -and
            ([ContracSmoke.Native]::GetWindowLongW($_.Handle, -16) -band 0x10000) })
    if ($incidentPane.Count -ne 1) {
        throw 'Expected one messages list with WS_TABSTOP.'
    }
    $incidentInitiallyVisible = & $visible $incidentPane[0]
    if (-not $ApplicationUserModelId) {
        $savedHidden = $savedBefore.ShowMessagesKind -eq 'DWord' -and $savedBefore.ShowMessages -eq 0
        if ($incidentInitiallyVisible -eq $savedHidden) {
            throw 'Messages visibility at startup did not match ShowMessages.'
        }
    }
    $visibleScrollbars = { @($controls | Where-Object { $_.Class -eq 'ScrollBar' -and (& $visible $_) }) }
    $assertIncidents = {
        if (@(& $visibleScrollbars).Count -ne 0) {
            throw 'Chart view has a visible native scrollbar control.'
        }
        if (-not (& $visible $incidentPane[0]) -or
            [ContracSmoke.Native]::Text($incidentPane[0].Handle) -cne $startupRows -or
            [ContracSmoke.Native]::GetWindowLongW($incidentPane[0].Handle, -16) -ne $incidentStyle) {
            throw 'The same messages list, startup rows and style should be visible.'
        }
    }
    $buttons = @{}
    $chartButtons = @('1m', '10m', '1h', '24h', 'auto', '50', '100', '250', '1000', 'More actions')
    # "Restore defaults" is only on show when the list is not the defaults.
    $panelButtons = @('Back to the chart', 'Add', 'Change', 'Show messages')
    foreach ($label in ($chartButtons + $panelButtons + 'Restore defaults')) {
        $found = @($controls | Where-Object { $_.Class -eq 'Button' -and $_.Text -ceq $label })
        if ($found.Count -ne 1) { throw "Missing control: $label" }
        $buttons[$label] = $found[0]
    }
    foreach ($label in $chartButtons) {
        if (-not (& $visible $buttons[$label])) { throw "Control is not shown: $label" }
    }
    $unit = @($controls | Where-Object { $_.Class -eq 'Static' -and $_.Text -ceq 'ms' })
    if ($unit.Count -ne 1 -or -not (& $visible $unit[0])) { throw 'Missing control: ms' }
    $chart = @($controls | Where-Object { $_.Class -eq 'ContracChart' })
    if ($chart.Count -ne 1 -or -not (& $visible $chart[0])) { throw 'Missing control: chart' }
    $statusPattern = '\A(\d+ ms \(range \d+ to \d+\) average \d+(\.\d)?|Offline \d+ (s|m \d+ s|h \d+ m)|Connecting)\z'
    $lossPattern = '\A(\d+(\.\d)?|<0\.1)% lost\z'
    $status = @($controls | Where-Object { $_.Class -eq 'Static' -and $_.Text -cmatch $statusPattern })
    if ($status.Count -ne 1 -or -not (& $visible $status[0])) { throw 'Missing control: status line' }
    $loss = @($controls | Where-Object { $_.Class -eq 'Static' -and $_.Text -cmatch $lossPattern })
    if ($loss.Count -ne 1 -or -not (& $visible $loss[0])) { throw 'Missing control: loss figure' }
    # Everything the chart view shows, which the settings panel takes the place of.
    $chartView = @($chartButtons | ForEach-Object { $buttons[$_] }) + $unit[0] + $chart[0] + $status[0] + $loss[0] + $incidentPane[0]

    # The settings panel is opened with its menu command (230).
    $removeButtons = { @($controls | Where-Object { $_.Class -eq 'Button' -and (& $visible $_) -and
                [ContracSmoke.Native]::Text($_.Handle) -cmatch '\ARemove \S+\z' }) }
    $visibleEdits = { @($controls | Where-Object { $_.Class -eq 'Edit' -and (& $visible $_) }) }
    $captions = @{}
    foreach ($caption in @('Settings', 'Probe addresses', 'Log folder')) {
        $found = @($controls | Where-Object { $_.Class -eq 'Static' -and $_.Text -ceq $caption })
        if ($found.Count -ne 1) { throw "Missing settings caption: $caption" }
        $captions[$caption] = $found[0]
    }
    $panelAlways = @($panelButtons | ForEach-Object { $buttons[$_] }) + @($captions.Values)
    foreach ($control in ($panelAlways + $buttons['Restore defaults'])) {
        if (& $visible $control) { throw "Settings control is shown before Settings is opened: $($control.Text)" }
    }
    if (@(& $removeButtons).Count -ne 0) { throw 'An address row is shown before Settings is opened.' }
    $waitFor = { param([scriptblock]$condition)
        $timer = [Diagnostics.Stopwatch]::StartNew()
        while ($timer.ElapsedMilliseconds -lt 5000) { if (& $condition) { return $true }; Start-Sleep -Milliseconds 50 }
        return $false
    }
    $incidentToggle = $buttons['Show messages']
    if (([ContracSmoke.Native]::GetWindowLongW($incidentToggle.Handle, -16) -band 0x10000) -eq 0) {
        throw 'Show messages is not a tab stop.'
    }
    $openSettings = {
        if (-not [ContracSmoke.Native]::PostMessage($window, 0x111, [IntPtr]230, [IntPtr]::Zero)) { throw 'Could not open Settings.' }
        if (-not (& $waitFor { (& $visible $incidentToggle) -and -not (& $visible $chart[0]) })) {
            throw 'Settings did not replace the chart.'
        }
    }
    $clickIncidentToggle = {
        $command = [IntPtr][ContracSmoke.Native]::GetDlgCtrlID($incidentToggle.Handle)
        if ($command -eq [IntPtr]::Zero -or
            -not [ContracSmoke.Native]::PostMessage($window, 0x111, $command, $incidentToggle.Handle)) {
            throw 'Could not click Show messages.'
        }
    }
    & $openSettings
    foreach ($control in $chartView) {
        if (& $visible $control) { throw "Still shown behind Settings: $($control.Class) '$($control.Text)'" }
    }
    foreach ($control in $panelAlways) {
        if (-not (& $visible $control)) { throw "Missing settings control: $($control.Text)" }
    }
    # The list is the saved one, or the four defaults when nothing is saved. A packaged
    # app keeps its settings where this script cannot read them, so there only the
    # shape of the list is checked.
    $defaultAddresses = @('1.1.1.2', '8.8.8.8', '208.67.222.222', '9.9.9.9')
    $rows = @(& $removeButtons)
    $shown = @($rows | ForEach-Object { [ContracSmoke.Native]::Text($_.Handle).Substring(7) })
    if ($shown.Count -lt 1 -or $shown.Count -gt 8) { throw "Settings lists $($shown.Count) probe addresses." }
    $parsed = [Net.IPAddress]::None
    foreach ($address in $shown) {
        if (-not [Net.IPAddress]::TryParse($address, [ref]$parsed)) { throw "Settings lists something that is not an address: $address" }
        $label = @($controls | Where-Object { $_.Class -eq 'Static' -and (& $visible $_) -and
                [ContracSmoke.Native]::Text($_.Handle) -ceq $address })
        if ($label.Count -ne 1) { throw "Settings does not show the address of a row: $address" }
    }
    if (-not $ApplicationUserModelId) {
        $expected = if ($null -ne $savedBefore.Providers) { $savedBefore.Providers } else { $defaultAddresses }
        if (Compare-Object $shown $expected -SyncWindow 0) {
            throw "Settings lists $($shown -join ', ') where $($expected -join ', ') was expected."
        }
    }
    # Any address can be removed except the last one.
    $enabledRows = @($rows | Where-Object { [ContracSmoke.Native]::IsWindowEnabled($_.Handle) })
    if ($enabledRows.Count -ne $(if ($rows.Count -gt 1) { $rows.Count } else { 0 })) {
        throw "$($enabledRows.Count) of $($rows.Count) addresses can be removed."
    }
    $atDefaults = -not (Compare-Object $shown $defaultAddresses -SyncWindow 0)
    if ((& $visible $buttons['Restore defaults']) -eq $atDefaults) {
        throw 'Restore defaults is on show exactly when the list is not the defaults; here it is the other way round.'
    }
    $addFields = @(& $visibleEdits)
    if ($addFields.Count -ne 1 -or [ContracSmoke.Native]::Text($addFields[0].Handle) -ne '') {
        throw 'Settings does not show one empty field for a new address.'
    }
    $canAdd = $rows.Count -lt 8
    if ([ContracSmoke.Native]::IsWindowEnabled($addFields[0].Handle) -ne $canAdd -or
        [ContracSmoke.Native]::IsWindowEnabled($buttons['Add'].Handle) -ne $canAdd) {
        throw 'The field for a new address and Add are usable exactly when the list has fewer than eight.'
    }
    $closeSettings = {
        $back = $buttons['Back to the chart']
        $backCommand = [IntPtr][ContracSmoke.Native]::GetDlgCtrlID($back.Handle)
        if ($backCommand -eq [IntPtr]::Zero -or
            -not [ContracSmoke.Native]::PostMessage($window, 0x111, $backCommand, $back.Handle)) {
            throw 'Could not go back from Settings.'
        }
        if (-not (& $waitFor { (& $visible $chart[0]) -and -not (& $visible $incidentToggle) })) {
            throw 'Going back did not bring the chart back.'
        }
    }
    if (-not $incidentInitiallyVisible) {
        $toggledIncidentLog = $true
        & $clickIncidentToggle
    }
    & $closeSettings
    if (-not (& $waitFor { @(& $visibleEdits).Count -eq 0 -and @(& $removeButtons).Count -eq 0 -and
                -not (& $visible $buttons['Back to the chart']) -and -not (& $visible $buttons['Change']) -and (& $visible $loss[0]) })) {
        throw 'Settings controls stayed on show after going back.'
    }
    foreach ($control in $chartView) {
        if (-not (& $visible $control)) { throw "Not shown again after Settings: $($control.Class) '$($control.Text)'" }
    }
    $startupRows = [ContracSmoke.Native]::Text($incidentPane[0].Handle)
    if ($startupRows -cnotmatch '\AStarted on \S[^\r\n]*[^\S\r\n]+\S[^\r\n]*\r\nContrac version: \S[^\r\n]*\z') {
        throw 'Missing the two startup messages with their start date, time and version.'
    }
    if ($ExpectedReleaseVersion -and ($startupRows -split '\r\n')[1] -cne "Contrac version: $ExpectedReleaseVersion") {
        throw 'The messages list did not report the installed release version.'
    }
    $incidentStyle = [ContracSmoke.Native]::GetWindowLongW($incidentPane[0].Handle, -16)
    & $assertIncidents
    foreach ($control in ($panelAlways + $buttons['Restore defaults'])) {
        if (& $visible $control) { throw "Settings control stayed on show: $($control.Text)" }
    }
    $assertBelowChart = { param($control)
        $chartRect = New-Object ContracSmoke.Native+Rectangle
        $panelRect = New-Object ContracSmoke.Native+Rectangle
        $statusRect = New-Object ContracSmoke.Native+Rectangle
        if (-not [ContracSmoke.Native]::GetWindowRect($chart[0].Handle, [ref]$chartRect) -or
            -not [ContracSmoke.Native]::GetWindowRect($control.Handle, [ref]$panelRect) -or
            -not [ContracSmoke.Native]::GetWindowRect($status[0].Handle, [ref]$statusRect) -or
            $panelRect.Top -lt $chartRect.Bottom -or $panelRect.Bottom -gt $statusRect.Top -or
            $panelRect.Top -ge $panelRect.Bottom) {
            throw 'The active panel overlaps the chart or status line, or has no height.'
        }
    }
    & $assertBelowChart $incidentPane[0]
    $measure = { param([IntPtr]$handle)
        $rect = New-Object ContracSmoke.Native+Rectangle
        if (-not [ContracSmoke.Native]::GetWindowRect($handle, [ref]$rect)) {
            throw "Cannot measure window handle $handle."
        }
        $rect
    }
    $shownChart = & $measure $chart[0].Handle
    $shownStatus = & $measure $status[0].Handle
    $shownWindow = & $measure $window
    $toggledIncidentLog = $true
    if (-not [ContracSmoke.Native]::PostMessage($window, 0x111, [IntPtr]238, [IntPtr]::Zero)) {
        throw 'Could not post the Messages command.'
    }
    if (-not (& $waitFor { -not (& $visible $incidentPane[0]) }) -or @(& $visibleEdits).Count -ne 0) {
        throw 'The Messages command did not hide the list without a replacement EDIT.'
    }
    if (-not (& $waitFor {
        $hiddenChart = & $measure $chart[0].Handle
        $hiddenChart.Top -eq $shownChart.Top -and $hiddenChart.Bottom -gt $shownChart.Bottom
    })) {
        throw 'The chart did not grow downward when messages were hidden.'
    }
    $hiddenStatus = & $measure $status[0].Handle
    $hiddenWindow = & $measure $window
    if (($hiddenWindow.Right - $hiddenWindow.Left) -ne ($shownWindow.Right - $shownWindow.Left) -or
        ($hiddenWindow.Bottom - $hiddenWindow.Top) -ne ($shownWindow.Bottom - $shownWindow.Top)) {
        throw 'Hiding messages changed the window size.'
    }
    if (-not (& $visible $status[0]) -or -not $hiddenStatus.Equals($shownStatus) -or
        [ContracSmoke.Native]::Text($status[0].Handle) -cnotmatch $statusPattern) {
        throw 'Hiding messages disrupted the status line.'
    }
    if (-not $ApplicationUserModelId) {
        $hiddenSetting = & $readSaved
        if ($hiddenSetting.ShowMessagesKind -ne 'DWord' -or $hiddenSetting.ShowMessages -ne 0) {
            throw 'Hiding messages did not save ShowMessages as DWORD 0.'
        }
    }
    & $openSettings
    & $clickIncidentToggle
    & $closeSettings
    if (-not $ApplicationUserModelId -and $null -ne (& $readSaved).ShowMessagesKind) {
        throw 'Re-checking Show messages did not clear the saved value.'
    }
    & $assertIncidents
    & $assertBelowChart $incidentPane[0]
    if (@(& $visibleEdits).Count -ne 0) { throw 'An EDIT is visible after restoring the messages list.' }
    if (-not (& $measure $chart[0].Handle).Equals($shownChart)) {
        throw 'Restoring messages did not return the chart to its previous size.'
    }
    $rectangle = New-Object ContracSmoke.Native+Rectangle
    if (-not [ContracSmoke.Native]::GetWindowRect($window, [ref]$rectangle)) { throw 'Cannot measure window.' }
    if ($PSBoundParameters.ContainsKey('WindowWidth')) {
        if (-not [ContracSmoke.Native]::MoveWindow($window, $rectangle.Left, $rectangle.Top, $WindowWidth, $WindowHeight, $true)) {
            throw 'Cannot resize the native window for capture.'
        }
    }
    if ($ObserveSeconds -gt 0) {
        if ($process.WaitForExit($ObserveSeconds * 1000)) { throw 'Application exited during the sampling observation.' }
    }
    $observedStatus = [ContracSmoke.Native]::Text($status[0].Handle)
    if ($observedStatus -cnotmatch $statusPattern) { throw "Unexpected status line: $observedStatus" }
    $observedLoss = [ContracSmoke.Native]::Text($loss[0].Handle)
    if ($observedLoss -cnotmatch $lossPattern) { throw "Unexpected loss figure: $observedLoss" }
    if (-not [ContracSmoke.Native]::GetWindowRect($window, [ref]$rectangle)) { throw 'Cannot measure capture dimensions.' }
    $captureWidth = $rectangle.Right - $rectangle.Left
    $captureHeight = $rectangle.Bottom - $rectangle.Top
    if ($PSBoundParameters.ContainsKey('WindowWidth') -and
        ($captureWidth -ne $WindowWidth -or $captureHeight -ne $WindowHeight)) {
        throw 'Actual native window dimensions differ from the requested capture dimensions.'
    }
    # Captures the window into a file and checks that the chart was drawn.
    $captureWindow = { param([string]$fileName)
        $bitmap = New-Object System.Drawing.Bitmap $captureWidth, $captureHeight
        $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
        try {
            $context = $graphics.GetHdc()
            try {
                if (-not [ContracSmoke.Native]::PrintWindow($window, $context, 2)) { throw 'Window capture failed.' }
            } finally { $graphics.ReleaseHdc($context) }
            $bitmap.Save((Join-Path $outputDirectory $fileName), [System.Drawing.Imaging.ImageFormat]::Png)
            # A chart that failed to draw is one flat colour. Any drawn chart has at
            # least a background and gridlines, whatever the theme.
            $chartRectangle = New-Object ContracSmoke.Native+Rectangle
            if (-not [ContracSmoke.Native]::GetWindowRect($chart[0].Handle, [ref]$chartRectangle)) { throw 'Cannot measure chart.' }
            $chartLeft = $chartRectangle.Left - $rectangle.Left
            $chartTop = $chartRectangle.Top - $rectangle.Top
            $chartRight = $chartRectangle.Right - $rectangle.Left
            $chartBottom = $chartRectangle.Bottom - $rectangle.Top
            if ($chartLeft -lt 0 -or $chartTop -lt 0 -or $chartRight -gt $captureWidth -or $chartBottom -gt $captureHeight -or
                ($chartRight - $chartLeft) -lt 100 -or ($chartBottom - $chartTop) -lt 100) {
                throw 'Chart is not a usable area inside the window.'
            }
            $chartColors = New-Object 'System.Collections.Generic.HashSet[int]'
            for ($y = $chartTop + 2; $y -lt $chartBottom - 2 -and $chartColors.Count -lt 2; $y += 3) {
                for ($x = $chartLeft + 2; $x -lt $chartRight - 2 -and $chartColors.Count -lt 2; $x += 3) {
                    $null = $chartColors.Add($bitmap.GetPixel($x, $y).ToArgb())
                }
            }
            if ($chartColors.Count -lt 2) { throw "Chart area of the capture is blank: $fileName" }
        } finally {
            $graphics.Dispose()
            $bitmap.Dispose()
        }
    }
    & $captureWindow 'window.png'
    $trayCheck = 'hides to the tray and restores with the chart drawn'

    # Minimising (WM_SYSCOMMAND, SC_MINIMIZE) hides the window in the notification
    # area, where the app lets go of what it draws the chart with. A click on its icon
    # (the icon's message, 0x8001, carrying WM_LBUTTONUP) must bring back a window
    # that draws again, at the size it had.
    if ($TrayRestore) {
    if (-not [ContracSmoke.Native]::PostMessage($window, 0x112, [IntPtr]0xF020, [IntPtr]::Zero)) { throw 'Could not minimise the window.' }
    if (-not (& $waitFor { -not [ContracSmoke.Native]::IsWindowVisible($window) })) { throw 'Minimising did not hide the window.' }
    Start-Sleep -Milliseconds 700
    if ($process.HasExited) { throw 'Application exited while hidden.' }
    if (-not [ContracSmoke.Native]::PostMessage($window, 0x8001, [IntPtr]::Zero, [IntPtr]0x202)) { throw 'Could not send the tray click.' }
    if (-not (& $waitFor { [ContracSmoke.Native]::IsWindowVisible($window) -and (& $visible $chart[0]) })) {
        throw 'The tray click did not bring the window back.'
    }
    Start-Sleep -Milliseconds 700
    $restored = New-Object ContracSmoke.Native+Rectangle
    if (-not [ContracSmoke.Native]::GetWindowRect($window, [ref]$restored)) { throw 'Cannot measure the restored window.' }
    if (($restored.Right - $restored.Left) -ne $captureWidth -or ($restored.Bottom - $restored.Top) -ne $captureHeight) {
        throw 'The window came back from the tray at a different size.'
    }
    $rectangle = $restored
    & $captureWindow 'window-restored.png'
    $restoredStatus = [ContracSmoke.Native]::Text($status[0].Handle)
    if ($restoredStatus -cnotmatch $statusPattern) { throw "Unexpected status line after restoring: $restoredStatus" }
    }

    # Packaged settings are virtualized; use the app to restore a previously hidden pane.
    if ($ApplicationUserModelId -and -not $incidentInitiallyVisible) {
        & $openSettings
        & $clickIncidentToggle
        & $closeSettings
        if (& $visible $incidentPane[0]) { throw 'Could not restore Show messages for the packaged app.' }
    }
    # WM_CLOSE: what the title bar's close button and Alt+F4 send.
    if (-not [ContracSmoke.Native]::PostMessage($window, 16, [IntPtr]::Zero, [IntPtr]::Zero)) {
        throw 'Could not ask the window to close.'
    }
    if (-not $process.WaitForExit(10000)) { throw 'Closing the window did not exit the application.' }
    [uint32]$exitCode = 0
    if (-not [ContracSmoke.Native]::GetExitCodeProcess($processHandle, [ref]$exitCode)) { throw 'Cannot read process exit code.' }
    if ($exitCode -ne 0) { throw "App exited with code $exitCode." }
    $savedAfter = & $readSaved
    if ((& $describeSaved $savedBefore) -cne (& $describeSaved $savedAfter)) {
        throw "The check changed the saved settings: '$(& $describeSaved $savedBefore)' became '$(& $describeSaved $savedAfter)'."
    }
    [ordered]@{
        architecture = $Architecture
        applicationUserModelId = $ApplicationUserModelId
        executableSha256 = (Get-FileHash -LiteralPath $executable -Algorithm SHA256).Hash
        capturedAt = [DateTimeOffset]::Now.ToString('o')
        observationSeconds = $ObserveSeconds
        captureWidth = $captureWidth
        captureHeight = $captureHeight
        screenshotSha256 = (Get-FileHash -LiteralPath (Join-Path $outputDirectory 'window.png') -Algorithm SHA256).Hash
        dpiAwareness = @('Unaware', 'SystemAware', 'PerMonitorAware')[$dpiAwareness]
        restoredScreenshotSha256 = if ($TrayRestore) { (Get-FileHash -LiteralPath (Join-Path $outputDirectory 'window-restored.png') -Algorithm SHA256).Hash } else { $null }
        hiddenDesktop = [bool]$HiddenDesktop
        checks = @(@('visible window', 'launch does not take focus', 'startup messages', 'expected controls', 'settings panel takes the window and gives it back', 'Messages command hides the list and Settings restores it', 'saved probes and log folder unchanged', 'status line text', 'window capture', 'chart not blank', $trayCheck, 'Close exits successfully') |
            Where-Object { ($checkFocus -or $_ -ne 'launch does not take focus') -and ($TrayRestore -or $_ -ne $trayCheck) })
        notVerified = @(@('clean machine', 'packaged identity', 'settings persistence', 'interactive Messages popup', 'live sampling', 'outage recovery', $trayCheck, 'tray icon and notifications', 'log export', 'upgrade', 'accessibility', 'Store screenshot readiness') |
            Where-Object { -not $TrayRestore -or $_ -ne $trayCheck })
    } | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath (Join-Path $outputDirectory 'smoke.json') -Encoding utf8
    Write-Host "PASS: native startup/capture/close smoke check. Evidence: $outputDirectory"
} finally {
    if ($null -eq $previousShowWindow) {
        Remove-Item Env:CONTRAC_SHOW_WINDOW -ErrorAction SilentlyContinue
    } else {
        $env:CONTRAC_SHOW_WINDOW = $previousShowWindow
    }
    if ($previousDpiContext -ne [IntPtr]::Zero) {
        $null = [ContracSmoke.Native]::SetThreadDpiAwarenessContext($previousDpiContext)
    }
    try {
        if ($process) {
            if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
            $process.Dispose()
        }
    } finally {
        try {
            if ($toggledIncidentLog -and -not $ApplicationUserModelId) {
                & $restoreIncidentSetting $savedBefore
            }
        } finally {
            if ($ownDesktop -ne [IntPtr]::Zero) { [ContracSmoke.Native]::LeaveDesktop($previousDesktop, $ownDesktop) }
        }
    }
}