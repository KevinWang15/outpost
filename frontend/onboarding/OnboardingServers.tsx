import { ArrowDown, ArrowUp, Monitor, Server } from 'lucide-react'

const routes = [
  {
    connection: 'On this computer',
    server: 'Local Outpost server',
    address: '127.0.0.1:6620',
    machine: 'build-01, gpu-02',
    location: 'Inside the company network',
    link: 'SSH to work machines',
    direction: ArrowDown,
  },
  {
    connection: 'Over HTTPS',
    server: 'Hosted Outpost server',
    address: 'outpost.example.com',
    machine: 'Home workstation',
    location: 'Behind your home router',
    link: 'Home machine connects out',
    direction: ArrowUp,
  },
]

export function OnboardingServers() {
  return (
    <figure className="onboarding-routes" aria-labelledby="onboarding-routes-heading">
      <div className="onboarding-map-node onboarding-route-root">
        <Monitor size={22} aria-hidden="true" />
        <span>
          <strong>Outpost Desktop</strong>
          <small>One window on your work computer</small>
        </span>
      </div>
      <ul className="onboarding-route-branches">
        {routes.map(({ connection, server, address, machine, location, link, direction: Direction }) => (
          <li className="onboarding-route" key={server}>
            <div className="onboarding-route-connection">
              <span>{connection}</span>
            </div>
            <div className="onboarding-map-node server">
              <img src="/outpost.svg" width="22" height="22" alt="" />
              <span>
                <strong>{server}</strong>
                <small>{address}</small>
              </span>
            </div>
            <div className="onboarding-route-link">
              <Direction size={16} aria-hidden="true" />
              {link}
            </div>
            <div className="onboarding-map-node">
              <Server size={18} aria-hidden="true" />
              <span>
                <strong>{machine}</strong>
                <small>{location}</small>
              </span>
            </div>
          </li>
        ))}
      </ul>
    </figure>
  )
}
