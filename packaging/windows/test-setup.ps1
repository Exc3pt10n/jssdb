# Tries the setup on a real Windows: test-setup.ps1 FOLDER [PREVIOUS], with the files that build.sh wrote there.
# PREVIOUS is the setup of the previous version in a ZIP. Without it the setup is installed over itself.
#
# Only for a computer that is thrown away afterwards, such as a runner of GitHub: it installs JSSDB for the current
# user and removes it again. An installation or example project that is already there stops it.
param([Parameter(Mandatory)][string]$Folder, [string]$Previous)
$ErrorActionPreference = 'Stop'

$here = $PSScriptRoot
$app = "$env:LOCALAPPDATA\Programs\JSSDB"
$bin = "$app\bin"
$example = "$env:USERPROFILE\JSSDB-Beispiel"
$temp = Join-Path ([IO.Path]::GetTempPath()) "jssdb-setup-$PID"

function Check([bool]$ok, [string]$what) {
    if (-not $ok) { throw "FAILED: $what" }
    Write-Host "ok: $what"
}

# Waits, unlike a plain call of a program with windows, and gives the exit code.
function Run([string]$exe, [string[]]$arguments) {
    $process = Start-Process $exe $arguments -PassThru
    if (-not $process.WaitForExit(180000)) { $process.Kill(); throw "$exe did not end within 3 minutes" }
    $process.ExitCode
}

function Setup([string]$exe, [string]$log) {
    $code = Run $exe '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$temp\$log`""
    Get-Content "$temp\$log" | Select-String 'jssdb version:' | Out-Host
    $code
}

# The exit code counts, and the text as one string.
function Call([string]$exe, [string[]]$arguments) {
    $text = & $exe @arguments 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) { throw ("FAILED: {0} {1} ended with 0x{2:x}`n{3}" -f $exe, "$arguments", $LASTEXITCODE, $text) }
    $text.Trim()
}

function UserPath { (Get-Item 'HKCU:\Environment').GetValue('Path', '', 'DoNotExpandEnvironmentNames') }
function InPath { @((UserPath) -split ';' | Where-Object { $_.TrimEnd('\') -eq $bin }).Count }

# Every file of the example with its content.
function Files {
    Get-ChildItem $example -Recurse -File -Force |
        ForEach-Object { "$($_.FullName) $((Get-FileHash $_.FullName).Hash)" } | Sort-Object | Out-String
}

$setup = @(Get-ChildItem $Folder -Filter 'JSSDB-Setup-*.exe')
$bare = @(Get-ChildItem $Folder -Filter 'jssdb-*.exe' | Where-Object Name -NotLike 'JSSDB-Setup-*')
Check ($setup.Count -eq 1 -and $bare.Count -eq 1) 'one setup and one program are there'
Check (-not (Test-Path $app) -and -not (Test-Path $example)) 'nothing is installed yet'
New-Item -ItemType Directory $temp | Out-Null
$before = UserPath

# First over a setup with a program that does not start, which is what the first installer was. Any program that
# dislikes the word `version` will do. It is signed, to try the place for that, by a certificate that nobody trusts.
$old = "$temp\old"
New-Item -ItemType Directory $old | Out-Null
Copy-Item "$env:SystemRoot\System32\hostname.exe" "$old\jssdb.exe"
Copy-Item "$here\Anleitung.html" $old
Set-Content "$old\LICENSE.txt" 'old'
Set-Content "$old\Lizenzen-Dritter.txt" 'old'
Copy-Item -Recurse "$here\beispiel" "$old\beispiel"
$iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
$certificate = New-SelfSignedCertificate -Type CodeSigningCert -Subject 'CN=JSSDB Test' -CertStoreLocation Cert:\CurrentUser\My
Set-Content "$temp\sign.ps1" @"
param([string]`$file)
`$signed = Set-AuthenticodeSignature `$file (Get-Item Cert:\CurrentUser\My\$($certificate.Thumbprint)) -HashAlgorithm SHA256
if (-not `$signed.SignerCertificate) { exit 1 }
"@
# Inno Setup puts the file, in quotation marks, in place of $f.
& $iscc /Qp /DSignieren ('/Ssignieren=pwsh.exe -NoProfile -File {0}\sign.ps1 $f' -f $temp) /DAppVersion=0.0.1 /DAppStand=old /DAppCommit=old "/DPaket=$old" "/DAusgabe=$temp" "$here\setup.iss"
Check ($LASTEXITCODE -eq 0) 'the older setup is built'
Check ((Setup "$temp\JSSDB-Setup-0.0.1-old.exe" 'old.log') -eq 100) 'a setup whose program does not start says so'
Check (Test-Path "$example\berichte") 'the example project is there'
foreach ($file in "$temp\JSSDB-Setup-0.0.1-old.exe", "$bin\jssdb.exe", "$app\unins000.exe") {
    # What is in the file itself. Get-AuthenticodeSignature would name Microsoft for a program of Windows.
    $signer = [Security.Cryptography.X509Certificates.X509Certificate]::CreateFromSignedFile($file)
    Check ($signer.GetCertHashString() -eq $certificate.Thumbprint) "signed: $(Split-Path $file -Leaf)"
}
Remove-Item "Cert:\CurrentUser\My\$($certificate.Thumbprint)"
# Its database is one that the first version handed out (873244d9b1) has written: the example, loaded, and two plan values.
Copy-Item -Recurse "$here\altes-projekt\*" $example
Add-Content "$example\berichte\umsatz_monat.yaml" '# mine'
Set-Content "$example\mine.txt" 'mine'
$mine = Files

Check ((Setup $setup[0].FullName 'new.log') -eq 0) 'the setup installs over the older version'
$exe = "$bin\jssdb.exe"
Check ((Get-FileHash $exe).Hash -eq (Get-FileHash $bare[0].FullName).Hash) 'the program is the one that was built'
Check ((Files) -eq $mine) 'the example project is untouched'
Check ((InPath) -eq 1) 'the program is in Path once'
$commit = $bare[0].BaseName.Split('-')[-1]
$version = Call $exe 'version'
Write-Host $version
Check ($version.Contains($commit)) 'the version names the commit'
# Windows chooses the address once per file, so copies get others.
foreach ($n in 1..8) {
    Copy-Item $exe "$temp\copy$n.exe"
    foreach ($again in 1..2) {
        if ((Call "$temp\copy$n.exe" 'version') -ne $version) { throw 'FAILED: another version' }
    }
}
Check $true '8 copies of the program start, twice each'

# As a new window finds it.
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')
Check ((Get-Command jssdb -CommandType Application).Source -eq $exe) 'a new window finds the program'
$data = "$example\datenbank"
function Format([string]$folder) { [IO.File]::ReadAllBytes("$folder\MANIFEST")[8] }
function Report { Call 'jssdb' 'app', 'bericht', $example, 'umsatz_warengruppe' }
function Plan { Call 'jssdb' 'sql', 'SELECT warengruppe, monat, differenz FROM umsatzplanung_journal ORDER BY monat', '--data', $data }
$report = Report
Write-Host $report
Check ($report.Contains('164.084,70') -and $report.Contains('28.604,80')) 'the old database gives the right report'
$plan = Plan
Write-Host $plan
Check ($plan.Contains('1234.50') -and $plan.Contains('777.00')) 'the plan values are there'
Check ((Format $data) -eq 1 -and -not (Test-Path "$data\format-1")) 'looking changes no format'
$old = @(Get-ChildItem $data -File | Where-Object Name -NotIn 'LOCK', '.gitignore' | Get-FileHash)
Call 'jssdb' 'checkpoint', '--data', $data | Out-Host
Call 'jssdb' 'app', 'pruefen', $example | Out-Host
Call 'jssdb' 'app', 'ausfuehren', $example, '--tabelle', 'auftraege_roh' | Out-Host
Check ((Format $data) -eq 2) 'the database has the new format'
Check ((Report) -eq $report -and (Plan) -eq $plan) 'report and plan values are the same as before'
$kept = @(Get-ChildItem "$data\format-1" -File)
$same = @($old | Where-Object { (Get-FileHash "$data\format-1\$(Split-Path $_.Path -Leaf)").Hash -eq $_.Hash })
Check ($kept.Count -eq $old.Count -and $same.Count -eq $old.Count) 'the database is kept as it was'

$mine = Files
Check ($mine.Contains("$example\datenbank\") -and $mine.Contains("$example\mine.txt")) 'the example has a database now'
function Uninstall {
    $uninstall = @(Get-ChildItem $app -Filter 'unins*.exe')
    Check ($uninstall.Count -eq 1) 'there is one uninstaller'
    Check ((Run $uninstall[0].FullName '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -eq 0) 'it uninstalls'
    # The last files go a moment later.
    foreach ($wait in 1..30) { if (Test-Path $app) { Start-Sleep 1 } }
    Check (-not (Test-Path $app)) 'the program is gone'
}
Uninstall
Write-Host "Path before: $before`nPath now:    $(UserPath)"
Check ((UserPath) -eq $before) 'Path is as before'
Check ((Files) -eq $mine) 'the example project with its database is still untouched'
Remove-Item -Recurse -Force $example

# The previous version, as it was published, and the example that it has loaded.
$from = $setup[0].FullName
if ($Previous) {
    Expand-Archive $Previous "$temp\previous"
    $from = (Get-ChildItem "$temp\previous" -Filter 'JSSDB-Setup-*.exe').FullName
}
Check ((Setup $from 'previous.log') -eq 0) "the previous version installs: $(Split-Path $from -Leaf)"
Write-Host (Call $exe 'version')
Call $exe 'app', 'ausfuehren', $example | Out-Host
$report = Report
Check ($report.Contains('164.084,70')) 'it loads the example'
$mine = Files
Check ((Setup $setup[0].FullName 'update.log') -eq 0) 'the setup installs over the previous version'
Check ((Call $exe 'version') -eq $version) 'the program is the new one'
Check ((Files) -eq $mine) 'the example project is untouched'
Check ((InPath) -eq 1) 'the program is in Path once'
Check ((Report) -eq $report) 'the report is the same as before'
Call $exe 'app', 'ausfuehren', $example | Out-Host
Check ((Report) -eq $report) 'also after a run'
Uninstall
Check ((UserPath) -eq $before) 'Path is as before'
Remove-Item -Recurse -Force $temp, $example
