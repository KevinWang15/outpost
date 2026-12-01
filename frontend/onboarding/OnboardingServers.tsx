// "One app, every server": the same Outpost Desktop window reaching machines through two
// servers, a local one at work and a hosted one at a public address.
import type { ReactNode } from 'react'
import { Building2, House, Monitor, Server } from 'lucide-react'

interface Hop {
  icon: ReactNode
  name: string
  detail: string
  server?: boolean
}

/** One route from the Desktop window to machines, top to bottom; `links` label the wires between them. */
function Route({ heading, icon, hops, links }: { heading: string; icon: ReactNode; hops: Hop[]; links: string[] }) {
  return (
    <div className="onboarding-route">
      <p className="onboarding-route-heading">
        {icon}
        {heading}
      </p>
      {hops.map((hop, index) => (
        <div key={hop.name} className="onboarding-route-step">
          {index > 0 && (
            <p className="onboarding-route-link">
              <span className="onboarding-route-wire" aria-hidden="true" />
              {links[index - 1]}
            </p>
          )}
          <div className={`onboarding-map-node${hop.server ? ' server' : ''}`}>
            {hop.icon}
            <span>
              <strong>{hop.name}</strong>
              <small>{hop.detail}</small>
            </span>
          </div>
        </div>
      ))}
    </div>
  )
}

const desktop: Hop = {
  icon: <Monitor size={18} aria-hidden="true" />,
  name: 'Outpost Desktop',
  detail: 'One window on your work computer',
}
const logo = <img src="/outpost.svg" width="22" height="22" alt="" />

export function OnboardingServers() {
  return (
    <div className="onboarding-routes">
      <Route
        heading="At work"
        icon={<Building2 size={15} aria-hidden="true" />}
        links={['On this computer', 'Your SSH']}
        hops={[
          desktop,
          { icon: logo, name: 'Local Outpost server', detail: '127.0.0.1:3000 · local mode', server: true },
          {
            icon: <Server size={18} aria-hidden="true" />,
            name: 'build-01, gpu-02',
            detail: 'Inside the company network',
          },
        ]}
      />
      <Route
        heading="Everywhere else"
        icon={<House size={15} aria-hidden="true" />}
        links={['Over HTTPS', 'The machine dials out']}
        hops={[
          desktop,
          { icon: logo, name: 'Hosted Outpost server', detail: 'outpost.example.com · public', server: true },
          {
            icon: <Server size={18} aria-hidden="true" />,
            name: 'Home workstation',
            detail: 'Behind your home router',
          },
        ]}
      />
    </div>
  )
}
