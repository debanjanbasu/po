// Scenario catalog (names, observables, declined cases):
// docs/device-testing.md § Tandem scenario catalog.
import type { Dict, Surface } from '../lib/types.ts';
import type { RunContext } from '../lib/run.ts';

export interface ScenarioEntry {
  name: string;
  description: string;
  run: (ctx: RunContext, surfaces: Surface[]) => Promise<void>;
  minPeers: number;
  nativeOnly?: true;
  seams?: Dict;
}

const SCENARIOS: ScenarioEntry[] = [
  { ...(await import('./smoke.ts')), minPeers: 1 },
  { ...(await import('./S1.ts')), minPeers: 2 },
  { ...(await import('./S2.ts')), minPeers: 2 },
  { ...(await import('./S3.ts')), minPeers: 2 },
  { ...(await import('./S4.ts')), minPeers: 2 },
  { ...(await import('./S5.ts')), minPeers: 2 },
  { ...(await import('./S7.ts')), minPeers: 2 },
  { ...(await import('./S8.ts')), minPeers: 2 },
  { ...(await import('./S9.ts')), minPeers: 2 },
  { ...(await import('./S10.ts')), minPeers: 1 },
  { ...(await import('./S11.ts')), minPeers: 1 },
  { ...(await import('./S12.ts')), minPeers: 1 },
  { ...(await import('./S13.ts')), minPeers: 1 },
  { ...(await import('./S14.ts')), minPeers: 2 },
  { ...(await import('./S15.ts')), minPeers: 2 },
  { ...(await import('./S16.ts')), minPeers: 1 },
  { ...(await import('./QR.ts')), minPeers: 2 },
  { ...(await import('./S17.ts')), minPeers: 3 },
  { ...(await import('./S18.ts')), minPeers: 1, nativeOnly: true },
  { ...(await import('./S19.ts')), minPeers: 1 },
  { ...(await import('./S20.ts')), minPeers: 1 },
  { ...(await import('./S21.ts')), minPeers: 3 },
];

export default SCENARIOS;
