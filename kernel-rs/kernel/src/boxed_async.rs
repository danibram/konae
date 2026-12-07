macro_rules! boxed_async {
    ($(async fn $name:ident<$lifetime:lifetime>($($args:tt)*) -> $result:ty $body:block)*) => {
        $(fn $name<$lifetime>($($args)*)
            -> std::pin::Pin<Box<dyn std::future::Future<Output = $result> + Send + $lifetime>>
        {
            Box::pin(async move $body)
        })*
    };
}

pub(crate) use boxed_async;
