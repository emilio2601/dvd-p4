// Independent polynomial long division for malformed, CRC-valid test inputs.
fn polynomial(data: &[u8]) -> u16 {
    let mut dividend = data.to_vec();
    dividend.extend_from_slice(&[0, 0]);
    for bit in 0..data.len() * 8 {
        if dividend[bit / 8] & (1 << (7 - bit % 8)) != 0 {
            for power in [0, 1, 14, 16] {
                let target = bit + power;
                dividend[target / 8] ^= 1 << (7 - target % 8);
            }
        }
    }
    u16::from_be_bytes(dividend[dividend.len() - 2..].try_into().unwrap())
}
pub fn repair_crc(data: &mut [u8]) {
    let split = (data.len() / 4 + data.len() / 16) * 2;
    data[2..4].fill(0);
    let mut goal = polynomial(&data[2..split]);
    let mut basis = [(0_u16, 0_u16); 16];
    for bit in 0..16 {
        let mut trial = data[2..split].to_vec();
        trial[bit / 8] ^= 1 << (7 - bit % 8);
        let mut value = polynomial(&trial) ^ goal;
        let mut mask = 1 << (15 - bit);
        while value != 0 {
            let lead = 15 - value.leading_zeros() as usize;
            if basis[lead].0 == 0 {
                basis[lead] = (value, mask);
                break;
            }
            value ^= basis[lead].0;
            mask ^= basis[lead].1;
        }
    }
    let mut answer = 0_u16;
    while goal != 0 {
        let lead = 15 - goal.leading_zeros() as usize;
        goal ^= basis[lead].0;
        answer ^= basis[lead].1;
    }
    data[2..4].copy_from_slice(&answer.to_be_bytes());
    let end = data.len() - 2;
    let crc = polynomial(&data[split..end]);
    data[end..].copy_from_slice(&crc.to_be_bytes());
}
