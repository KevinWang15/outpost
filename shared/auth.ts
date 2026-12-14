export interface AccountUser {
  id: string
  name: string
  email: string
  emailVerifiedAt: string | null
  createdAt: string
}
export interface GatewayServer {
  id: string
  name: string
  revision: string
  acknowledged: boolean
  online: boolean
  terminal?: boolean
}
export interface GatewayAccess {
  notice: string | null
  signupOpen: boolean
  recovery: boolean
  servers: GatewayServer[]
}
export interface AuthState {
  gateway?: GatewayAccess
  mode: 'local' | 'hosted'
  user: AccountUser | null
}
export interface AuthMessage {
  message: string
  email?: string
  devUrl?: string
}
export interface AccountSshKey {
  publicKey: string
  fingerprint: string
}
