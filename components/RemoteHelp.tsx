'use client';

/**
 * Remote help, the cashier's side (the Rust side is src-tauri/src/remote.rs).
 *   - an admin asks to connect: a box in front of everything, "Allow" / "Deny", with a countdown (no answer = Deny);
 *   - while connected: a red bar across the top, "<admin> is viewing and controlling this computer", with End,
 *     and Chat: messages from the admin (and "the admin sent you a file") open a small box under the bar.
 * Nothing here talks to the network: Rust does, and tells this screen what is happening.
 */
import { useEffect, useRef, useState } from 'react';

type Request = { session_id: string; admin_name: string; seconds: number };
type State = { state: 'idle' | 'connecting' | 'live'; admin_name: string; note?: string };
type Chat = { from: 'admin' | 'store' | 'system'; text: string; at: number };

const inTauri = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

export default function RemoteHelp() {
  const [request, setRequest] = useState<Request | null>(null);
  const [left, setLeft] = useState(0);
  const [session, setSession] = useState<State>({ state: 'idle', admin_name: '' });
  const [busy, setBusy] = useState(false);
  const [chat, setChat] = useState<Chat[]>([]);
  const [chatOpen, setChatOpen] = useState(false);
  const [unread, setUnread] = useState(0);
  const [draft, setDraft] = useState('');
  const requestRef = useRef<Request | null>(null);
  requestRef.current = request;
  const chatOpenRef = useRef(false);
  chatOpenRef.current = chatOpen;
  const listRef = useRef<HTMLDivElement>(null);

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
        if (e.payload.state === 'idle') {
          setRequest(null);
          setChat([]);
          setChatOpen(false);
          setUnread(0);
        }
      });
      const c = await listen<{ from: Chat['from']; text: string }>('remote-chat', (e) => {
        setChat((list) => [...list.slice(-99), { ...e.payload, at: Date.now() }]);
        setChatOpen(true);
        if (!chatOpenRef.current) setUnread((n) => n + 1);
      });
      if (gone) {
        a();
        b();
        c();
      } else {
        stop = [a, b, c];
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

  useEffect(() => {
    if (chatOpen) setUnread(0);
    listRef.current?.scrollTo({ top: listRef.current.scrollHeight });
  }, [chat, chatOpen]);

  async function sendChat() {
    const text = draft.trim();
    if (!text) return;
    setDraft('');
    setChat((list) => [...list.slice(-99), { from: 'store', text, at: Date.now() }]);
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      await invoke('remote_chat', { text });
    } catch (e) {
      setChat((list) => [...list, { from: 'system', text: `Not sent: ${e}`, at: Date.now() }]);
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
          {session.state === 'live' && (
            <button
              onClick={() => setChatOpen((o) => !o)}
              style={{ background: 'transparent', color: '#fff', border: '1px solid rgba(255,255,255,.7)', borderRadius: 6,
                       padding: '3px 12px', fontWeight: 600, cursor: 'pointer' }}
            >
              Chat{unread > 0 ? ` (${unread})` : ''}
            </button>
          )}
          <button
            onClick={end}
            style={{ background: '#fff', color: '#b91c1c', border: 0, borderRadius: 6, padding: '4px 14px', fontWeight: 700,
                     cursor: 'pointer' }}
          >
            End
          </button>
        </div>
      )}

      {session.state === 'live' && chatOpen && (
        <div
          aria-label="Chat with the admin"
          style={{
            position: 'fixed', top: 40, right: 12, width: 320, maxWidth: 'calc(100vw - 24px)', zIndex: 2147483646,
            background: '#fff', color: '#0f172a', borderRadius: 10, boxShadow: '0 12px 32px rgba(0,0,0,.28)',
            display: 'flex', flexDirection: 'column', overflow: 'hidden', fontSize: 14,
          }}
        >
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', padding: '8px 12px',
                        background: '#f1f5f9', fontWeight: 700 }}>
            <span>Chat with {session.admin_name || 'the admin'}</span>
            <button onClick={() => setChatOpen(false)} aria-label="Close chat"
                    style={{ border: 0, background: 'transparent', fontSize: 18, cursor: 'pointer', lineHeight: 1 }}>×</button>
          </div>
          <div ref={listRef} style={{ maxHeight: 260, minHeight: 80, overflowY: 'auto', padding: 10, display: 'flex',
                                      flexDirection: 'column', gap: 6 }}>
            {chat.length === 0 && <div style={{ color: '#64748b', fontSize: 13 }}>No messages yet.</div>}
            {chat.map((m, i) => (
              <div key={i} style={{
                alignSelf: m.from === 'store' ? 'flex-end' : m.from === 'system' ? 'center' : 'flex-start',
                background: m.from === 'store' ? '#16a34a' : m.from === 'system' ? 'transparent' : '#e2e8f0',
                color: m.from === 'store' ? '#fff' : m.from === 'system' ? '#64748b' : '#0f172a',
                fontSize: m.from === 'system' ? 12 : 14, padding: m.from === 'system' ? 0 : '6px 10px', borderRadius: 10,
                maxWidth: '85%', whiteSpace: 'pre-wrap', wordBreak: 'break-word',
              }}>{m.text}</div>
            ))}
          </div>
          <form onSubmit={(e) => { e.preventDefault(); sendChat(); }}
                style={{ display: 'flex', gap: 6, padding: 8, borderTop: '1px solid #e2e8f0' }}>
            <input value={draft} onChange={(e) => setDraft(e.target.value)} placeholder="Type a reply…"
                   style={{ flex: 1, padding: '6px 8px', border: '1px solid #cbd5e1', borderRadius: 6 }} />
            <button type="submit" style={{ padding: '6px 12px', border: 0, borderRadius: 6, background: '#16a34a', color: '#fff',
                                           fontWeight: 700, cursor: 'pointer' }}>Send</button>
          </form>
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
