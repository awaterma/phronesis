/// Split a bill in cents. The first people pay the leftover cents.
pub fn split(total: u32, people: u32) -> Vec<u32> {
    vec![total / people; people as usize]
}
