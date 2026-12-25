use super::ast::{Aggregate, AggregateKind, Arithmetic};
use super::eval::{Context, Scope, arithmetic, as_float, sized, type_error};
use super::seen::Seen;
use super::value::Value;
use crate::errors::{QueryError, QueryResult};

/// Collects the values of one group for one aggregate function.
pub struct Accumulator<'p> {
    aggregate: &'p Aggregate,
    seen: Seen,
    count: i64,
    /// The running sum, smallest or largest value.
    current: Value,
    /// The values for the functions that need all of them.
    values: Vec<Value>,
    percentile: Option<f64>,
}

impl<'p> Accumulator<'p> {
    pub fn new(aggregate: &'p Aggregate) -> Self {
        Self {
            aggregate,
            seen: Seen::default(),
            count: 0,
            current: Value::Null,
            values: Vec::new(),
            percentile: None,
        }
    }

    /// Adds the value of one row. Null does not count.
    pub fn add(&mut self, context: &Context<'_>, scope: &Scope<'_>) -> QueryResult<()> {
        let Some(argument) = &self.aggregate.argument else {
            self.count += 1;
            return Ok(());
        };
        if let Some(percentile) = &self.aggregate.percentile
            && self.percentile.is_none()
        {
            let percentile = as_float(&context.eval(percentile, scope)?);
            if !(0.0..=1.0).contains(&percentile) {
                return Err(QueryError::bad_request(
                    "A percentile must be a number between 0.0 and 1.0.",
                ));
            }
            self.percentile = Some(percentile);
        }
        let value = context.eval(argument, scope)?;
        if value == Value::Null {
            return Ok(());
        }
        if self.aggregate.distinct
            && !self
                .seen
                .insert(context.run, std::slice::from_ref(&value))?
        {
            return Ok(());
        }
        self.count += 1;
        match self.aggregate.kind {
            AggregateKind::Count => {}
            AggregateKind::Collect => {
                context.run.keep(&value)?;
                self.values.push(value);
            }
            AggregateKind::Min | AggregateKind::Max => {
                let order = value.sort_order(&self.current);
                let replaces = if self.aggregate.kind == AggregateKind::Min {
                    order.is_lt()
                } else {
                    order.is_gt()
                };
                if self.current == Value::Null || replaces {
                    self.current = value;
                }
            }
            AggregateKind::Sum | AggregateKind::Avg => {
                self.check_number(&value)?;
                let value = if self.aggregate.kind == AggregateKind::Avg {
                    Value::Float(as_float(&value))
                } else {
                    value
                };
                self.current = if self.current == Value::Null {
                    value
                } else {
                    arithmetic(Arithmetic::Add, &self.current, &value)?
                };
            }
            AggregateKind::StDev
            | AggregateKind::StDevP
            | AggregateKind::PercentileCont
            | AggregateKind::PercentileDisc => {
                self.check_number(&value)?;
                self.values.push(value);
            }
        }
        Ok(())
    }

    /// The result for the group.
    pub fn finish(mut self) -> QueryResult<Value> {
        Ok(match self.aggregate.kind {
            AggregateKind::Count => Value::Int(self.count),
            AggregateKind::Collect => sized(Value::list(self.values))?,
            AggregateKind::Min | AggregateKind::Max => self.current,
            AggregateKind::Sum if self.count == 0 => Value::Int(0),
            AggregateKind::Sum => self.current,
            AggregateKind::Avg if self.count == 0 => Value::Null,
            AggregateKind::Avg => Value::Float(as_float(&self.current) / self.count as f64),
            AggregateKind::StDev => Value::Float(self.deviation(1.0)),
            AggregateKind::StDevP => Value::Float(self.deviation(0.0)),
            AggregateKind::PercentileCont | AggregateKind::PercentileDisc => {
                self.values.sort_by(Value::sort_order);
                self.percentile_value()
            }
        })
    }

    fn check_number(&self, value: &Value) -> QueryResult<()> {
        if matches!(value, Value::Int(_) | Value::Float(_)) {
            return Ok(());
        }
        Err(type_error("An aggregate function", "a number", value))
    }

    fn deviation(&self, correction: f64) -> f64 {
        let count = self.values.len() as f64;
        if count <= correction {
            return 0.0;
        }
        let mean = self.values.iter().map(as_float).sum::<f64>() / count;
        let squares: f64 = self
            .values
            .iter()
            .map(|value| (as_float(value) - mean).powi(2))
            .sum();
        (squares / (count - correction)).sqrt()
    }

    fn percentile_value(&self) -> Value {
        let (Some(percentile), Some(last)) = (self.percentile, self.values.len().checked_sub(1))
        else {
            return Value::Null;
        };
        if self.aggregate.kind == AggregateKind::PercentileDisc {
            let rank = (percentile * self.values.len() as f64).ceil() as usize;
            return self.values[rank.saturating_sub(1).min(last)].clone();
        }
        let position = percentile * last as f64;
        let below = position.floor() as usize;
        let above = position.ceil() as usize;
        let (low, high) = (as_float(&self.values[below]), as_float(&self.values[above]));
        Value::Float(low + (high - low) * (position - below as f64))
    }
}
