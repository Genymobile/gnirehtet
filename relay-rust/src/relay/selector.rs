/*
 * Copyright (C) 2017 Genymobile
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

use log::*;
use mio::{Event, Evented, Events, Poll, PollOpt, Ready, Token};
use slab::Slab;
use std::io;
use std::rc::Rc;
use std::time::Duration;

const TAG: &str = "Selector";

pub trait EventHandler {
    fn on_ready(&self, selector: &mut Selector, event: Event);
}

impl<F> EventHandler for F
where
    F: Fn(&mut Selector, Event),
{
    fn on_ready(&self, selector: &mut Selector, event: Event) {
        self(selector, event);
    }
}

pub struct Selector {
    poll: Poll,
    handlers: Slab<Rc<dyn EventHandler>>,
    // tokens to be removed after all the current poll events are executed
    tokens_to_remove: Vec<Token>,
}

impl Selector {
    pub fn create() -> io::Result<Self> {
        Ok(Self {
            poll: Poll::new()?,
            handlers: Slab::with_capacity(1024),
            tokens_to_remove: Vec::new(),
        })
    }

    pub fn register<E, H>(
        &mut self,
        handle: &E,
        handler: H,
        interest: Ready,
        opts: PollOpt,
    ) -> io::Result<Token>
    where
        E: Evented + ?Sized,
        H: EventHandler + 'static,
    {
        let token = Token(self.handlers.insert(Rc::new(handler)));
        if let Err(err) = self.poll.register(handle, token, interest, opts) {
            // remove the token we just added
            self.handlers.remove(token.0);
            Err(err)
        } else {
            Ok(token)
        }
    }

    pub fn reregister<E>(
        &mut self,
        handle: &E,
        token: Token,
        interest: Ready,
        opts: PollOpt,
    ) -> io::Result<()>
    where
        E: Evented + ?Sized,
    {
        self.poll.reregister(handle, token, interest, opts)
    }

    pub fn deregister<E>(&mut self, handle: &E, token: Token) -> io::Result<()>
    where
        E: Evented + ?Sized,
    {
        // On kqueue, reregistering with empty interest already removes both
        // filters. Still release the handler, which may own the last socket
        // reference, after all events in this batch have been processed.
        if let Err(err) = self.poll.deregister(handle) {
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err);
            }
        }
        self.tokens_to_remove.push(token);
        Ok(())
    }

    fn clean_removed_tokens(&mut self) {
        for &token in &self.tokens_to_remove {
            // Repeated deregistration may queue the same token twice.
            let _ = self.handlers.try_remove(token.0);
        }
        self.tokens_to_remove.clear();
    }

    pub fn poll(&mut self, events: &mut Events, timeout: Option<Duration>) -> io::Result<usize> {
        self.poll.poll(events, timeout)
    }

    pub fn run_handlers(&mut self, events: &Events) {
        for event in events {
            debug!(target: TAG, "event={:?}", event);
            let handler = self
                .handlers
                .get_mut(event.token().0)
                .expect("Token not found")
                .clone();
            handler.on_ready(self, event);
        }

        // remove the tokens marked as removed
        self.clean_removed_tokens();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mio::net::TcpListener;

    fn register_listener(selector: &mut Selector) -> (TcpListener, Token) {
        let listener = TcpListener::bind(&"127.0.0.1:0".parse().unwrap()).unwrap();
        let handler = |_: &mut Selector, _: Event| {};
        let token = selector
            .register(&listener, handler, Ready::readable(), PollOpt::level())
            .unwrap();
        (listener, token)
    }

    #[test]
    fn release_handler_after_empty_interest() {
        let mut selector = Selector::create().unwrap();
        let (listener, token) = register_listener(&mut selector);

        // TCP connections stop polling while waiting for the final ACK.
        selector
            .reregister(&listener, token, Ready::empty(), PollOpt::level())
            .unwrap();
        selector.deregister(&listener, token).unwrap();

        // Other events in the same batch may still refer to this token.
        assert!(selector.handlers.contains(token.0));
        selector.run_handlers(&Events::with_capacity(1));
        assert!(!selector.handlers.contains(token.0));
    }

    #[test]
    fn deregister_twice_in_one_batch() {
        let mut selector = Selector::create().unwrap();
        let (listener, token) = register_listener(&mut selector);

        selector.deregister(&listener, token).unwrap();
        selector.deregister(&listener, token).unwrap();

        assert!(selector.handlers.contains(token.0));
        selector.run_handlers(&Events::with_capacity(1));
        assert!(!selector.handlers.contains(token.0));
    }
}
