/** Filesystem paths reported by a target, independent of the server or browser OS. */
export const windowsDriveRoot = /^[A-Za-z]:[\\/]/
export const absoluteMachinePath = (path: string) => path.startsWith('/') || windowsDriveRoot.test(path)
