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
#[derive(Clone, Debug)]
pub struct Machine {
    pub general: [u16; 16],
    pub system: [u16; 24],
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
        }
    }
}
impl Machine {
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
                                if n == 2 && value != 1 {
                                    return Err(Error::Unsupported);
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
        let mut line = 0;
        for _ in 0..1024 {
            let Some(&command) = commands.get(line) else {
                return Ok(Action::Continue);
            };
            match self.execute(command)? {
                Action::Continue => line += 1,
                Action::Break => return Ok(Action::Continue),
                Action::Goto(n) => {
                    if n == 0 || usize::from(n) > commands.len() {
                        return Err(Error::Value);
                    }
                    line = usize::from(n - 1);
                }
                action => return Ok(action),
            }
        }
        Err(Error::Budget)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_instruction_preserves_registers() {
        let mut vm = Machine::default();
        let before = vm.system;
        // Audio changes first, then an unsupported angle rejects the instruction.
        assert_eq!(
            vm.execute([0x51, 0, 0, 0x81, 0, 0x82, 0, 0]),
            Err(Error::Unsupported)
        );
        assert_eq!(vm.system, before);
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
