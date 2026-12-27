//! What the real Wii Menu asks for is looked at before it happens, so that the player loses
//! nothing by it (spec 03h sections 4.1 and 6.2).

use super::{Context, Transport, wii, word};
use wii::{Asked, Effect, Guard, Response};

/// The host could not copy a save, so it stays as it is.
const DENIED: i32 = -102;

impl Transport {
    /// Copies the saves the request at `address` is about to change to the host. Returns the
    /// answer when the request must not be carried out.
    pub(super) fn guard(&mut self, address: u32, cx: &mut Context<'_>) -> Option<Response> {
        if !cx
            .services
            .wii
            .as_ref()
            .is_some_and(|wii| wii.disc.is_menu())
        {
            return None;
        }
        let state = self.wii.as_mut()?;
        let block = cx.read_ram(address, 64)?;
        let argument = |index: usize| word(block, index + 3);
        let path = self
            .descriptors
            .get(&(word(block, 2) as i32))
            .map(|descriptor| descriptor.path());
        let asked = match (word(block, 0), path) {
            (1, _) => {
                let path = cx.path(argument(0))?;
                if path.starts_with("/dev/") {
                    return None;
                }
                Asked::Open {
                    path,
                    mode: argument(1),
                }
            }
            (6, Some("/dev/fs")) => Asked::Files {
                number: argument(0),
                input: cx.read_ram(argument(1), argument(2) as usize)?,
            },
            (7, Some("/dev/es")) => {
                let (inputs, _) = cx.vectors(argument(3), argument(1), argument(2))?;
                let input = inputs.iter().next()?;
                let title = cx.read_ram(input.address, 8)?.first_chunk::<8>()?;
                Asked::Title {
                    number: argument(0),
                    title: u64::from_be_bytes(*title),
                }
            }
            _ => return None,
        };
        let titles = match state.guard(asked) {
            Guard::Keep(titles) => titles,
            Guard::Refuse(result) => return Some(Response::result(result)),
            Guard::Format(path) => {
                return Some(Response::result(0).effect(Effect::FormatRefused(path)));
            }
        };
        for title in titles {
            if let Err(error) = cx.host.keep_save(title, state.save_of(title)) {
                cx.host.log(&format!(
                    "the Wii Menu may not change the save of {title:016x}: {error}"
                ));
                return Some(Response::result(DENIED));
            }
            state.save_kept(title);
        }
        None
    }
}
