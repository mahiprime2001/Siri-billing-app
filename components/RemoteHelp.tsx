'use client';

/**
 * Remote help, the cashier's side (the Rust side is src-tauri/src/remote.rs).
 *   - an admin asks to connect: a box in front of everything, "Allow" / "Deny", with a countdown (no answer = Deny);
 *   - while connected: a red bar across the top, "<admin> is viewing and controlling this computer", with End.
 * Nothing here talks to the network: Rust does, and tells this screen what is happening.
 */
import { useEffect, useRef, useState } from 'react';

type Request = { session_id: string; admin_name: string; seconds: number };
type State = { state: 'idle' | 'connecting' | 'live'; admin_name: string; note?: string };

const inTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

export default function RemoteHelp() {
  const [request, setRequest] = useState<Request | null>(null);
  const [left, setLeft] = useState(0);
  const [session, setSession] = useState<State>({ state: 'idle', admin_name: '' });
  const [busy, setBusy] = useState(false);
  const requestRef = useRef<Request | null>(null);
  requestRef.current = request;

  useEffect(() => {
    if (!inTauri()) return;
    let stop: Array<() => void> = [];
    let gone = false;
    (async () => {
      const { listen } = await import('@tauri-apps/api/event');
      const a = await listen<Request>('remote-request', (e) => {
        setRequest(e.payload);
        setLeft(e.payload.seconds);
      });
      const b = await listen<State>('remote-state', (e) => {
        setSession(e.payload);
        if (e.payload.state === 'idle') setRequest(null);
      });
      if (gone) {
        a();
        b();
      } else {
        stop = [a, b];
      }
    })();
    return () => {
      gone = true;
      stop.forEach((f) => f());
    };
  }, []);

  useEffect(() => {
    if (!request) return;
    const t = setInterval(() => setLeft((s) => Math.max(0, s - 1)), 1000);
    return () => clearInterval(t);
  }, [request]);

  useEffect(() => {
    if (request && left === 0) setRequest(null); // Rust says no to siri-api by itself at the same moment
  }, [left, request]);

  async function answer(allow: boolean) {
    const r = requestRef.current;
    if (!r || busy) return;
    setBusy(true);
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('remote_respond', { sessionId: r.session_id, allow });
      if (allow) setSession({ state: 'connecting', admin_name: r.admin_name });
    } catch (e) {
      console.warn('remote_respond failed:', e);
    } finally {
      setRequest(null);
      setBusy(false);
    }
  }

  async function end() {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('remote_end');
    } catch (e) {
      console.warn('remote_end failed:', e);
    }
    setSession({ state: 'idle', admin_name: '' });
  }

  return (
    <>
      {session.state !== 'idle' && (
        <div
          role="status"
          style={{
            position: 'fixed', top: 0, left: 0, right: 0, zIndex: 2147483646, display: 'flex', alignItems: 'center',
            justifyContent: 'center', gap: 16, padding: '6px 12px', background: '#b91c1c', color: '#fff',
            fontSize: 14, fontWeight: 600, boxShadow: '0 2px 8px rgba(0,0,0,.25)',
          }}
        >
          <span>
            {session.state === 'live'
              ? `${session.admin_name || 'An admin'} is viewing and controlling this computer`
              : `Connecting ${session.admin_name || 'an admin'} to this computer…`}
          </span>
          <button
            onClick={end}
            style={{ background: '#fff', color: '#b91c1c', border: 0, borderRadius: 6, padding: '4px 14px', fontWeight: 700,
                     cursor: 'pointer' }}
          >
            End
          </button>
        </div>
      )}

      {request && (
        <div
          role="dialog"
          aria-modal="true"
          style={{
            position: 'fixed', inset: 0, zIndex: 2147483647, background: 'rgba(15,23,42,.55)', display: 'flex',
            alignItems: 'center', justifyContent: 'center', padding: 16,
          }}
        >
          <div style={{ background: '#fff', borderRadius: 12, padding: 24, maxWidth: 420, width: '100%',
                        boxShadow: '0 20px 50px rgba(0,0,0,.3)', color: '#0f172a' }}>
            <div style={{ fontSize: 18, fontWeight: 700, marginBottom: 8 }}>Remote help request</div>
            <p style={{ fontSize: 15, lineHeight: 1.5, margin: '0 0 6px' }}>
              <b>{request.admin_name}</b> wants to see and control this computer to help you.
            </p>
            <p style={{ fontSize: 13, color: '#64748b', margin: '0 0 18px' }}>
              You can press <b>End</b> on the red bar at any time. Refused automatically in {left} s.
            </p>
            <div style={{ display: 'flex', gap: 10, justifyContent: 'flex-end' }}>
              <button
                disabled={busy}
                onClick={() => answer(false)}
                style={{ padding: '8px 18px', borderRadius: 8, border: '1px solid #cbd5e1', background: '#fff',
                         fontWeight: 600, cursor: 'pointer' }}
              >
                Deny
              </button>
              <button
                disabled={busy}
                onClick={() => answer(true)}
                style={{ padding: '8px 18px', borderRadius: 8, border: 0, background: '#16a34a', color: '#fff',
                         fontWeight: 700, cursor: 'pointer' }}
              >
                Allow
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
