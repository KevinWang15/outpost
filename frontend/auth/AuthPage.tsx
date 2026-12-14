import { useState, type FormEvent, type MouseEvent, type ReactNode } from 'react'
import { pagePaths } from '../../shared/pages'
import { ArrowRight, CheckCircle2, Eye, EyeOff, Mail, MailCheck } from 'lucide-react'
import type { AuthMessage } from '../../shared/auth'
import { api, ApiError } from '../api'
import { touchInput } from '../browser'
import { useAuth } from './useAuth'
import { useShowError } from '../ui/error-context'

function AuthLink({ href, children }: { href: string; children: ReactNode }) {
  const { navigate } = useAuth()
  function follow(event: MouseEvent<HTMLAnchorElement>) {
    if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return
    event.preventDefault()
    navigate(href)
  }
  return (
    <a href={href} onClick={follow}>
      {children}
    </a>
  )
}
export default function AuthPage({ path }: { path: string }) {
  const { refresh, navigate, gateway } = useAuth()
  const signupOpen = gateway?.signupOpen ?? true
  const recovery = gateway?.recovery ?? true
  const autoFocus = !touchInput()
  const [temporary, setTemporary] = useState('')
  const kind =
    path === pagePaths.signup && signupOpen
      ? 'signup'
      : path === pagePaths.verifyEmail && signupOpen
        ? 'verify'
        : path === pagePaths.forgotPassword && recovery
          ? 'forgot'
          : path === pagePaths.resetPassword && recovery
            ? 'reset'
            : 'login'
  const parameters = new URLSearchParams(window.location.search)
  const token = parameters.get('token') ?? ''
  const [email, setEmail] = useState(parameters.get('email') ?? '')
  const [name, setName] = useState(''),
    [password, setPassword] = useState(''),
    [confirmation, setConfirmation] = useState('')
  const [showPassword, setShowPassword] = useState(false),
    [busy, setBusy] = useState(false)
  const showError = useShowError()
  const [unverified, setUnverified] = useState(false)
  const [message, setMessage] = useState('')
  const [devUrl, setDevUrl] = useState('')
  const [complete, setComplete] = useState(false)
  // The error window's title when the form fails.
  const failures = {
    login: 'Could not sign in',
    signup: 'Could not create the account',
    verify: 'Could not verify the email',
    forgot: 'Could not send the reset email',
    reset: 'Could not reset the password',
  }
  const login = kind === 'login' && !temporary
  const heading = login && gateway ? 'gateway' : kind
  const titles = {
    login: temporary ? 'Choose a new password.' : 'Welcome back.',
    gateway: (
      <>
        <span className="auth-prefix">Sign in to </span>Outpost Gateway
      </>
    ),
    signup: 'Create your Outpost account.',
    verify: 'Verify your email.',
    forgot: 'Forgot your password?',
    reset: 'Choose a new password.',
  }
  const subtitles = {
    login: temporary
      ? 'Replace your temporary password before connecting a server.'
      : 'Sign in to open your machines and sessions.',
    gateway: signupOpen ? 'Sign in to access your servers.' : 'Sign in with the account your admin provided.',
    signup: gateway
      ? 'Verify your email before pairing a server.'
      : 'Add your machines and run coding sessions on them.',
    verify: token
      ? 'Confirm your email to sign in to Outpost.'
      : 'Open the link in your inbox, or request a fresh one below.',
    forgot: 'We’ll email you a link to reset it.',
    reset: 'Use at least 8 characters to protect your account.',
  }
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    setUnverified(false)
    setBusy(true)
    try {
      if ((kind === 'signup' || kind === 'reset' || !!temporary) && password !== confirmation)
        throw new Error('Passwords do not match.')
      const address = email.trim().toLowerCase()
      if (kind === 'login') {
        const result = await api<{ passwordChangeRequired?: boolean }>(
          '/auth/login',
          'POST',
          temporary ? { email: address, password: temporary, newPassword: password } : { email: address, password },
        )
        if (result.passwordChangeRequired) {
          setTemporary(password)
          setPassword('')
          return
        }
        await refresh()
        navigate(pagePaths.workspace)
      } else if (kind === 'signup') {
        const result = await api<AuthMessage>('/auth/signup', 'POST', { email: address, name: name.trim(), password })
        setPassword('')
        setConfirmation('')
        setComplete(true)
        setMessage(result.message)
        setDevUrl(result.devUrl ?? '')
      } else if (kind === 'verify' && token) {
        await api('/auth/verify-email', 'POST', { token })
        await refresh()
        navigate(pagePaths.workspace)
      } else if (kind === 'reset') {
        if (!token) throw new Error('Open the password reset link from your email.')
        const result = await api<AuthMessage>('/auth/reset-password', 'POST', { token, password })
        setComplete(true)
        setPassword('')
        setConfirmation('')
        setMessage(result.message)
      } else {
        const result = await api<AuthMessage>(
          kind === 'forgot' ? '/auth/forgot-password' : '/auth/resend-verification',
          'POST',
          { email: address },
        )
        setMessage(result.message)
        setDevUrl(result.devUrl ?? '')
      }
    } catch (problem) {
      showError(failures[kind], problem)
      setUnverified(problem instanceof ApiError && problem.code === 'email-not-verified')
    } finally {
      setBusy(false)
    }
  }
  const fields = !complete && (kind !== 'verify' || !token)
  const needsEmail = !temporary && kind !== 'reset' && !(kind === 'verify' && token)
  const needsPassword = ['login', 'signup', 'reset'].includes(kind)
  return (
    <div className="auth-shell">
      <div className="auth-story">
        <a className="brand" href={pagePaths.workspace}>
          <img className="brand-mark" src="/outpost.svg" width="42" height="42" alt="" />
          <span>{gateway ? 'Outpost Gateway' : 'Outpost'}</span>
        </a>
        <div className="auth-story-copy">
          {gateway ? (
            <>
              <h1>Connect to your own Outpost server.</h1>
              <p>Pair a server to access your machines and sessions here. Your history index stays on that server.</p>
            </>
          ) : (
            <>
              <h1>Run coding agents on your machines.</h1>
              <p>
                Start a session in a project directory and reconnect from your browser or Outpost Desktop. Your agent
                keeps working on the machine when you disconnect.
              </p>
            </>
          )}
        </div>
      </div>
      <main className="auth-main">
        <div className="auth-card">
          <h2>{titles[heading]}</h2>
          <p className="auth-subtitle">{subtitles[heading]}</p>
          {message && (
            <div className="auth-message" role="status">
              <CheckCircle2 size={16} aria-hidden="true" />
              <p>{message}</p>
            </div>
          )}
          {devUrl && (
            <div className="auth-dev-link">
              <strong>Local development email</strong>
              <p>Email delivery is simulated for this local instance.</p>
              <AuthLink href={new URL(devUrl).pathname + new URL(devUrl).search}>
                {kind === 'forgot' ? 'Open password reset link' : 'Open verification link'} <ArrowRight size={14} />
              </AuthLink>
            </div>
          )}
          <form onSubmit={submit}>
            {fields && (
              <>
                {kind === 'signup' && (
                  <label>
                    Name
                    <input
                      required
                      name="name"
                      autoComplete="name"
                      value={name}
                      maxLength={80}
                      onChange={event => setName(event.target.value)}
                      autoFocus={autoFocus}
                      enterKeyHint="next"
                      placeholder="Your name"
                    />
                  </label>
                )}
                {needsEmail && (
                  <label>
                    Email
                    <input
                      required
                      type="email"
                      name="email"
                      autoComplete="email"
                      value={email}
                      maxLength={254}
                      onChange={event => setEmail(event.target.value)}
                      autoFocus={autoFocus && kind !== 'signup'}
                      enterKeyHint={needsPassword ? 'next' : 'go'}
                      placeholder="you@example.com"
                    />
                  </label>
                )}
                {needsPassword && (
                  <div className="auth-password">
                    <label htmlFor="auth-password">{temporary ? 'New password' : 'Password'}</label>
                    <div className="password-field">
                      <input
                        required
                        id="auth-password"
                        type={showPassword ? 'text' : 'password'}
                        name="password"
                        autoComplete={login ? 'current-password' : 'new-password'}
                        enterKeyHint={login ? 'go' : 'next'}
                        minLength={login ? 1 : 8}
                        maxLength={1024}
                        value={password}
                        onChange={event => setPassword(event.target.value)}
                        placeholder={login ? 'Your password' : 'At least 8 characters'}
                      />
                      <button
                        type="button"
                        className="icon-button"
                        aria-label={showPassword ? 'Hide password' : 'Show password'}
                        onClick={() => setShowPassword(!showPassword)}
                      >
                        {showPassword ? <EyeOff size={16} aria-hidden="true" /> : <Eye size={16} aria-hidden="true" />}
                      </button>
                    </div>
                  </div>
                )}
                {(kind === 'signup' || kind === 'reset' || !!temporary) && (
                  <label>
                    Confirm password
                    <input
                      required
                      type={showPassword ? 'text' : 'password'}
                      name="confirmation"
                      autoComplete="new-password"
                      enterKeyHint="go"
                      minLength={8}
                      maxLength={1024}
                      value={confirmation}
                      onChange={event => setConfirmation(event.target.value)}
                      placeholder="Repeat your password"
                    />
                  </label>
                )}
              </>
            )}
            {unverified && (
              <p className="auth-recovery">
                <AuthLink href={`${pagePaths.verifyEmail}?email=${encodeURIComponent(email)}`}>
                  Resend verification email
                </AuthLink>
              </p>
            )}
            {!complete && (
              <button className="button primary auth-submit" disabled={busy || (kind === 'reset' && !token)}>
                {busy
                  ? 'Please wait…'
                  : kind === 'signup'
                    ? 'Create account'
                    : kind === 'verify'
                      ? token
                        ? 'Verify email'
                        : 'Resend verification email'
                      : kind === 'forgot'
                        ? 'Send reset link'
                        : kind === 'reset'
                          ? 'Reset password'
                          : temporary
                            ? 'Save password and sign in'
                            : 'Sign in'}
                {kind === 'verify' && token ? (
                  <MailCheck size={16} aria-hidden="true" />
                ) : kind === 'verify' || kind === 'forgot' ? (
                  <Mail size={16} aria-hidden="true" />
                ) : (
                  <ArrowRight size={16} aria-hidden="true" />
                )}
              </button>
            )}
          </form>
          <div className="auth-links">
            {kind === 'signup' && complete && (
              <p>
                <AuthLink href={`${pagePaths.verifyEmail}?email=${encodeURIComponent(email)}`}>
                  Resend verification email
                </AuthLink>
              </p>
            )}
            {kind === 'login' ? (
              <>
                {temporary ? (
                  <button
                    type="button"
                    className="button"
                    onClick={() => {
                      setTemporary('')
                      setPassword('')
                      setConfirmation('')
                    }}
                  >
                    Back to sign in
                  </button>
                ) : (
                  <>
                    {recovery && <AuthLink href={pagePaths.forgotPassword}>Forgot password?</AuthLink>}
                    {signupOpen && (
                      <p>
                        New to Outpost? <AuthLink href={pagePaths.signup}>Create an account</AuthLink>
                      </p>
                    )}
                  </>
                )}
              </>
            ) : (
              <p>
                <AuthLink href={pagePaths.login}>Back to sign in</AuthLink>
                {kind === 'reset' && !token && (
                  <>
                    {' '}
                    · <AuthLink href={pagePaths.forgotPassword}>Request a reset link</AuthLink>
                  </>
                )}
              </p>
            )}
          </div>
        </div>
      </main>
    </div>
  )
}
