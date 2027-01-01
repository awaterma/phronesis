use crate::price;

pub struct Cart {
    pub items: u32,
}

/// What the customer pays, in dollars.
pub fn total(cart: &Cart) -> u32 {
    cart.items * price::each()
}
