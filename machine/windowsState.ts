import { windowsQuery } from './windows'

let checked: string | undefined

/** Windows AF_UNIX sockets and enrollment credentials inherit the per-user state directory ACL. */
export function checkWindowsState(directory: string) {
  if (checked === directory) return
  windowsQuery(
    `
$root = Get-Item -LiteralPath $env:OUTPOST_CHECK_DIRECTORY -Force
if (!$root.PSIsContainer -or ($root.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Invalid state directory' }
$acl = $root.GetAccessControl()
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
$trusted = @($sid.Value, 'S-1-5-18', 'S-1-5-32-544')
if ($trusted -notcontains $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value) { throw 'Invalid owner' }
foreach ($rule in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
  if ($rule.AccessControlType -eq 'Allow' -and $trusted -notcontains $rule.IdentityReference.Value) { throw 'State directory is shared' }
}
`,
    { ...process.env, OUTPOST_CHECK_DIRECTORY: directory },
  )
  checked = directory
}
