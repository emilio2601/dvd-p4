//! Eight-byte DVD commands. The caller owns domain and register updates.
use crate::{Error, Result, word};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Continue,
    Break,
    Goto(u8),
    Exit,
    Link {
        kind: u8,
        value: u16,
        button: u8,
    },
    Title {
        local: bool,
        title: u8,
        chapter: u16,
    },
    System {
        call: bool,
        space: u8,
        set: u8,
        title: u8,
        menu: u8,
        pgc: u16,
        resume_cell: u8,
    },
}
/// Command-table failure with its one-based source line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunError {
    pub error: Error,
    pub line: usize,
}
#[derive(Clone, Debug)]
pub struct Machine {
    pub general: [u16; 16],
    pub system: [u16; 24],
    random_state: u32,
}
impl Default for Machine {
    fn default() -> Self {
        let mut system = [0; 24];
        system[0] = u16::from_be_bytes(*b"en");
        system[2] = 62;
        system[3] = 1;
        system[8] = 1024;
        system[13] = 15;
        system[14] = 0x0c00;
        system[16] = 0xffff;
        system[18] = 0xffff;
        Self {
            general: [0; 16],
            system,
            random_state: 1,
        }
    }
}
impl Machine {
    /// Supplies the platform seed. Tests can use a fixed seed.
    pub fn seed_random(&mut self, seed: u32) {
        self.random_state = seed;
    }

    fn random(&mut self, maximum: u16) -> Result<u16> {
        if maximum == 0 {
            return Err(Error::Value);
        }
        // A full-period 32-bit affine generator. Range reduction uses the high
        // product, so it has one bounded draw and does not expose low-bit cycles.
        self.random_state = self
            .random_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let offset = (u64::from(self.random_state) * u64::from(maximum)) >> 32;
        Ok(1 + u16::try_from(offset).map_err(|_| Error::Value)?)
    }
    fn register(&self, n: u8) -> Result<u16> {
        match n {
            0..=15 => Ok(self.general[usize::from(n)]),
            128..=151 => Ok(self.system[usize::from(n - 128)]),
            _ => Err(Error::Value),
        }
    }
    fn comparison(&self, op: u8, l: u8, r: u16, immediate: bool) -> Result<bool> {
        let a = self.register(l)?;
        let b = if immediate {
            r
        } else {
            self.register(u8::try_from(r).map_err(|_| Error::Value)?)?
        };
        Ok(match op {
            1 => a & b != 0,
            2 => a == b,
            3 => a != b,
            4 => a >= b,
            5 => a > b,
            6 => a <= b,
            7 => a < b,
            _ => return Err(Error::Value),
        })
    }
    /// # Errors
    /// Rejects invalid operands and command types outside the supported subset.
    pub fn execute(&mut self, c: [u8; 8]) -> Result<Action> {
        let mut next = self.clone();
        let action = next.execute_inner(c)?;
        *self = next;
        Ok(action)
    }
    #[allow(clippy::too_many_lines)]
    fn execute_inner(&mut self, c: [u8; 8]) -> Result<Action> {
        let kind = c[0] >> 5;
        let direct = c[0] & 16 != 0;
        let set = c[0] & 15;
        let compare = (c[1] >> 4) & 7;
        let command = c[1] & 15;
        if kind > 3 {
            return Err(Error::Unsupported);
        }
        if kind <= 1 && set != 0 || kind == 0 && direct {
            return Err(Error::Value);
        }
        if compare != 0 {
            let matches = if kind == 1 && direct || kind == 2 {
                self.comparison(compare, c[6], u16::from(c[7]), false)?
            } else if kind == 3 {
                self.comparison(
                    compare,
                    c[2],
                    if c[1] & 128 != 0 {
                        word(&c, 6)?
                    } else {
                        u16::from(c[7])
                    },
                    c[1] & 128 != 0,
                )?
            } else {
                self.comparison(
                    compare,
                    c[3],
                    if c[1] & 128 != 0 {
                        word(&c, 4)?
                    } else {
                        u16::from(c[5])
                    },
                    c[1] & 128 != 0,
                )?
            };
            if !matches {
                return Ok(Action::Continue);
            }
        }
        match kind {
            0 => match command {
                0 => Ok(Action::Continue),
                1 => Ok(Action::Goto(c[7])),
                2 => Ok(Action::Break),
                3 => {
                    let level = u16::from(c[6] & 15);
                    if !(1..=8).contains(&level) {
                        return Err(Error::Value);
                    }
                    // Parental requests always take the accepted branch.
                    self.system[13] = self.system[13].max(level);
                    Ok(Action::Goto(c[7]))
                }
                _ => Err(Error::Unsupported),
            },
            1 if direct => match command {
                0 => Ok(Action::Continue),
                1 => Ok(Action::Exit),
                2 | 3 | 5 => Ok(Action::Title {
                    local: command != 2,
                    title: c[5] & 0x7f,
                    chapter: if command == 5 { word(&c, 2)? } else { 1 },
                }),
                6 | 8 => Ok(Action::System {
                    call: command == 8,
                    space: c[5] >> 6,
                    set: c[4],
                    title: c[3],
                    menu: c[5] & 15,
                    pgc: word(&c, 2)?,
                    resume_cell: if command == 8 { c[4] } else { 0 },
                }),
                _ => Err(Error::Unsupported),
            },
            1 => Self::link(c),
            2 => {
                if compare != 0 && command != 0 {
                    return Err(Error::Value);
                }
                match set {
                    0 => {}
                    1 => {
                        for n in 0..3 {
                            let v = c[3 + n];
                            if v & 128 != 0 {
                                let value = if direct {
                                    u16::from(v & 127)
                                } else {
                                    self.register(v & 127)?
                                };
                                if n == 2 && !(1..=9).contains(&value) {
                                    return Err(Error::Value);
                                }
                                if n == 0 && value > 7 && value != 15 || n == 1 && value > 127 {
                                    return Err(Error::Value);
                                }
                                self.system[1 + n] = value;
                            }
                        }
                    }
                    6 => {
                        self.system[8] = if direct {
                            word(&c, 4)?
                        } else {
                            self.register(c[5])?
                        };
                    }
                    _ => return Err(Error::Unsupported),
                }
                Self::link(c)
            }
            3 => {
                if compare != 0 && command != 0 {
                    return Err(Error::Value);
                }
                let dest = usize::from(c[3]);
                if dest >= 16 {
                    return Err(Error::Value);
                }
                let value = if direct {
                    word(&c, 4)?
                } else {
                    self.register(c[5])?
                };
                let old = self.general[dest];
                self.general[dest] = match set {
                    0 => old,
                    1 => value,
                    3 => old.saturating_add(value),
                    4 => old.saturating_sub(value),
                    5 => old.saturating_mul(value),
                    6 => old.checked_div(value).unwrap_or(u16::MAX),
                    7 => {
                        if value == 0 {
                            u16::MAX
                        } else {
                            old % value
                        }
                    }
                    8 => self.random(value)?,
                    9 => old & value,
                    10 => old | value,
                    11 => old ^ value,
                    _ => return Err(Error::Unsupported),
                };
                Self::link(c)
            }
            _ => Err(Error::Unsupported),
        }
    }
    fn link(c: [u8; 8]) -> Result<Action> {
        let kind = c[1] & 15;
        if kind == 0 {
            return Ok(Action::Continue);
        }
        let button = c[6] >> 2;
        let value = match kind {
            1 => u16::from(c[7] & 31),
            4 => word(&c, 6)? & 0x7fff,
            5 => word(&c, 6)? & 0x3ff,
            6 | 7 => u16::from(c[7]),
            _ => return Err(Error::Unsupported),
        };
        Ok(Action::Link {
            kind,
            value,
            button: if kind == 4 { 0 } else { button },
        })
    }
    /// Executes one command table. Navigation actions return to the caller.
    /// # Errors
    /// Rejects invalid branches, unsupported commands, and loops over the budget.
    pub fn run(&mut self, commands: &[[u8; 8]]) -> Result<Action> {
        self.run_reported(commands).map_err(|failure| failure.error)
    }
    /// Executes a table and identifies the command that failed.
    /// # Errors
    /// Returns invalid operands, unsupported commands, or the execution budget.
    pub fn run_reported(&mut self, commands: &[[u8; 8]]) -> core::result::Result<Action, RunError> {
        let mut line = 0;
        for _ in 0..1024 {
            let Some(&command) = commands.get(line) else {
                return Ok(Action::Continue);
            };
            match self.execute(command).map_err(|error| RunError {
                error,
                line: line + 1,
            })? {
                Action::Continue => line += 1,
                Action::Break => return Ok(Action::Continue),
                Action::Goto(n) => {
                    if n == 0 || usize::from(n) > commands.len() {
                        return Err(RunError {
                            error: Error::Value,
                            line: line + 1,
                        });
                    }
                    line = usize::from(n - 1);
                }
                action => return Ok(action),
            }
        }
        Err(RunError {
            error: Error::Budget,
            line: line + 1,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reported_failure_has_the_executed_line_after_a_branch() {
        let table = [
            [0, 1, 0, 0, 0, 0, 0, 3],
            [0, 0, 0, 0, 0, 0, 0, 0],
            [0, 4, 0, 0, 0, 0, 0, 0],
        ];
        assert_eq!(
            Machine::default().run_reported(&table),
            Err(RunError {
                error: Error::Unsupported,
                line: 3
            })
        );
        assert_eq!(Machine::default().run(&table), Err(Error::Unsupported));
    }
    #[test]
    fn parental_requests_accept_all_levels_and_take_the_authored_branch() {
        for initial in [1, 4, 8, 15] {
            for level in 1..=8 {
                let mut machine = Machine::default();
                machine.system[13] = initial;
                // Accept jumps over the rejected-path Exit, then reads SPRM 13.
                let table = [
                    [0, 3, 0, 0, 0, 0, level, 3],
                    [0x30, 1, 0, 0, 0, 0, 0, 0],
                    [0x61, 0, 0, 5, 0, 0x8d, 0, 0],
                ];
                assert_eq!(machine.run(&table), Ok(Action::Continue));
                assert_eq!(machine.system[13], initial.max(u16::from(level)));
                assert_eq!(machine.general[5], initial.max(u16::from(level)));
            }
        }
    }
    #[test]
    fn parental_request_conditions_values_and_branch_limits_apply() {
        let mut machine = Machine::default();
        machine.system[13] = 1;
        // Only request level 8 when GPRM 0 equals 1.
        let command = [0, 0xa3, 0, 0, 0, 1, 8, 1];
        assert_eq!(machine.execute(command), Ok(Action::Continue));
        assert_eq!(machine.system[13], 1);
        machine.general[0] = 1;
        assert_eq!(machine.execute(command), Ok(Action::Goto(1)));
        assert_eq!(machine.system[13], 8);
        for level in [0, 9, 14, 15] {
            assert_eq!(
                machine.execute([0, 3, 0, 0, 0, 0, level, 1]),
                Err(Error::Value)
            );
            assert_eq!(machine.system[13], 8);
        }
        for target in [0, 2] {
            assert_eq!(
                machine.run_reported(&[[0, 3, 0, 0, 0, 0, 4, target]]),
                Err(RunError {
                    error: Error::Value,
                    line: 1
                })
            );
        }
        assert_eq!(machine.run(&[[0, 3, 0, 0, 0, 0, 4, 1]]), Err(Error::Budget));
    }
    #[test]
    fn stream_selection_accepts_fixed_angles_and_restores_saved_preferences() {
        let mut machine = Machine::default();
        let restore = [0x41, 0, 0, 0x8c, 0x8d, 0x8e, 0, 0];
        for angle in 1..=9 {
            machine
                .execute([0x51, 0, 0, 0x82, 0xc2, 0x80 | angle, 0, 0])
                .unwrap();
            assert_eq!(&machine.system[1..4], &[2, 66, u16::from(angle)]);
            machine.general[12..15].copy_from_slice(&[0, 65, u16::from(angle)]);
            machine.execute(restore).unwrap();
            assert_eq!(&machine.system[1..4], &[0, 65, u16::from(angle)]);
        }
        for angle in [0, 10, 127] {
            machine.general[14] = angle;
            machine.general[12] = 1;
            assert_eq!(machine.execute(restore), Err(Error::Value));
            assert_eq!(&machine.system[1..4], &[0, 65, 9]);
        }
    }
    #[test]
    fn random_set_is_bounded_reproducible_and_transactional() {
        let mut a = Machine::default();
        let mut b = Machine::default();
        a.seed_random(7);
        b.seed_random(7);
        let mut choices = 0_u8;
        for _ in 0..100 {
            // SET RND, immediate maximum 6, destination GPRM 5.
            let command = [0x78, 0, 0, 5, 0, 6, 0, 0];
            a.execute(command).unwrap();
            b.execute(command).unwrap();
            assert_eq!(a.general[5], b.general[5]);
            assert!((1..=6).contains(&a.general[5]));
            choices |= 1 << (a.general[5] - 1);
        }
        assert_eq!(choices, 0x3f);
        a.execute([0x78, 0, 0, 5, 0, 1, 0, 0]).unwrap();
        assert_eq!(a.general[5], 1);
        a.general[2] = u16::MAX;
        a.execute([0x68, 0, 0, 5, 0, 2, 0, 0]).unwrap();
        assert!((1..=u16::MAX).contains(&a.general[5]));
        let before = a.clone();
        assert_eq!(a.execute([0x78, 0, 0, 5, 0, 0, 0, 0]), Err(Error::Value));
        assert_eq!(a.random_state, before.random_state);
        assert_eq!(a.general, before.general);
        // Unsupported link must also roll back the draw.
        assert!(a.execute([0x78, 2, 0, 5, 0, 6, 0, 31]).is_err());
        assert_eq!(a.random_state, before.random_state);
        assert_eq!(a.general, before.general);
    }
    #[test]
    fn authored_control_flow_and_registers() {
        let mut vm = Machine::default();
        assert_eq!(
            vm.run(&[
                [0x71, 0, 0, 0, 0, 7, 0, 0],
                [0, 0xa1, 0, 0, 0, 7, 0, 4],
                [0x30, 1, 0, 0, 0, 0, 0, 0],
                [0x30, 2, 0, 0, 0, 2, 0, 0]
            ]),
            Ok(Action::Title {
                local: false,
                title: 2,
                chapter: 1
            })
        );
        assert_eq!(vm.general[0], 7);
        vm.execute([0x51, 0, 0, 0x81, 0, 0, 0, 0]).unwrap();
        assert_eq!(vm.system[1], 1);
        assert_eq!(vm.run(&[[0, 1, 0, 0, 0, 0, 0, 1]]), Err(Error::Budget));
        assert_eq!(
            vm.execute([0xe0, 0, 0, 0, 0, 0, 0, 0]),
            Err(Error::Unsupported)
        );
    }
}
